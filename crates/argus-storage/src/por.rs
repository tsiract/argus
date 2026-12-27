//! PoR **settlement**: the consumer's confirmation turns a delivered retrieval
//! into a paid [`Meter::RetrievalServed`] — or a slashable fault.
//!
//! Storage (PoSt) proves data *persists*; PoR proves it was *delivered*, and
//! delivery is what gets paid. The consumer holds both the promised content
//! hash and the bytes it received, so it can settle a retrieval with one
//! equation:
//!
//! ```text
//!  bytes + Receipt ──H(bytes) == content_hash?──▶ pay  (Meter::RetrievalServed)
//!                     │
//!                     ├── mismatch            ──▶ fault (slash candidate)
//!                     ├── units > bytes served ──▶ fault (byte inflation)
//!                     └── requester == responder ─▶ drop (self-dealing)
//! ```
//!
//! The consumer's confirmation is the trigger precisely so a hoster cannot
//! self-issue valid receipts and bill the network for retrievals that never
//! happened. Tying payment to the *consumer's* check is also where **self-
//! dealing is excluded**: a peer paying itself would mint OBOL from nothing,
//! so `requester == responder` is dropped rather than settled.

use std::collections::BTreeSet;

use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use argus_core::wire::{Meter, Receipt};

use crate::proofs::verify_retrieval;

/// Why a delivery failed to settle as a paid retrieval — a **slash candidate**.
/// The epoch loop turns each into an econ-layer stake penalty; this layer only
/// *detects* it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetrievalFault {
    /// The bytes do not hash to the promised content hash.
    HashMismatch,
    /// The receipt bills for more units than were actually delivered.
    ByteInflation {
        /// Units the receipt claimed.
        claimed: u64,
        /// Bytes actually delivered.
        delivered: u64,
    },
    /// The same receipt (`responder`, `nonce`) was already settled — a replay.
    Duplicate {
        /// The hoster that re-submitted the receipt.
        responder: NodeId,
        /// The receipt nonce that repeated.
        nonce: u64,
    },
}

/// The settlement of one delivered retrieval.
#[derive(Clone, Debug)]
pub enum RetrievalOutcome {
    /// The delivery verified: the hoster earned this meter.
    Paid(Meter),
    /// Verified, but `requester == responder` — dropped, no payout.
    SelfDealt,
    /// The delivery could not be proven: a fault to slash.
    Fault(RetrievalFault),
}

/// Confirms delivered retrievals, settling each into a paid meter or a fault.
///
/// Remembers which `(responder, nonce)` pairs it has already **paid**, so a
/// replayed receipt is caught as a [`RetrievalFault::Duplicate`] instead of
/// paying twice. In a production node this set is persisted per epoch; the
/// contract is identical.
#[derive(Clone, Debug, Default)]
pub struct RetrievalBook {
    paid: BTreeSet<(NodeId, u64)>,
}

impl RetrievalBook {
    /// Create an empty book.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Confirm one delivered retrieval against the promised `content_hash`.
    ///
    /// The steps, in order: the bytes must hash to `content_hash`; the receipt
    /// must not bill more `units` than were delivered; a `requester` paying its
    /// own `responder` is dropped as self-dealing; and a receipt already paid
    /// is a replay. Everything else settles into a [`Meter::RetrievalServed`].
    pub fn confirm(
        &mut self,
        content_hash: Hash,
        bytes: &[u8],
        receipt: &Receipt,
    ) -> RetrievalOutcome {
        if verify_retrieval(content_hash, bytes).is_err() {
            return RetrievalOutcome::Fault(RetrievalFault::HashMismatch);
        }
        let delivered = bytes.len() as u64;
        if receipt.units > delivered {
            return RetrievalOutcome::Fault(RetrievalFault::ByteInflation {
                claimed: receipt.units,
                delivered,
            });
        }
        // Self-dealing: a peer may not pay itself into existence.
        if receipt.requester == receipt.responder {
            return RetrievalOutcome::SelfDealt;
        }
        let key = (receipt.responder, receipt.nonce);
        if self.paid.contains(&key) {
            return RetrievalOutcome::Fault(RetrievalFault::Duplicate {
                responder: receipt.responder,
                nonce: receipt.nonce,
            });
        }
        self.paid.insert(key);
        RetrievalOutcome::Paid(Meter::RetrievalServed(receipt.clone()))
    }

    /// Number of retrievals settled (paid).
    #[must_use]
    pub fn len(&self) -> usize {
        self.paid.len()
    }

    /// Whether nothing has been settled yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paid.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use argus_core::time::Epoch;

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    fn receipt(responder: NodeId, requester: NodeId, nonce: u64, units: u64) -> Receipt {
        Receipt {
            responder,
            requester,
            nonce,
            epoch: Epoch(5),
            units,
            signature: Vec::new(),
        }
    }

    #[test]
    fn honest_delivery_is_paid() {
        let hoster = node(1);
        let consumer = node(2);
        let body = b"the bytes the consumer asked for";
        let hash = Hash::of(body);
        let receipt = receipt(hoster, consumer, 7, body.len() as u64);

        let mut book = RetrievalBook::new();
        match book.confirm(hash, body, &receipt) {
            RetrievalOutcome::Paid(Meter::RetrievalServed(settled)) => {
                assert_eq!(settled.responder, hoster);
                assert_eq!(settled.units, body.len() as u64);
            }
            other => panic!("expected a paid settlement, got {other:?}"),
        }
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn tampered_bytes_are_a_fault() {
        let body = b"genuine payload";
        let hash = Hash::of(body);
        let receipt = receipt(node(1), node(2), 1, body.len() as u64);

        let mut book = RetrievalBook::new();
        let outcome = book.confirm(hash, b"tampered payload!", &receipt);
        assert!(matches!(
            outcome,
            RetrievalOutcome::Fault(RetrievalFault::HashMismatch)
        ));
        assert!(book.is_empty(), "a fault must not be settled as paid");
    }

    #[test]
    fn byte_inflation_is_a_fault() {
        let body = b"short";
        let hash = Hash::of(body);
        // Claims far more bytes than were delivered.
        let receipt = receipt(node(1), node(2), 1, 1_000_000);

        let mut book = RetrievalBook::new();
        let outcome = book.confirm(hash, body, &receipt);
        assert!(matches!(
            outcome,
            RetrievalOutcome::Fault(RetrievalFault::ByteInflation {
                claimed: 1_000_000,
                delivered: 5,
            })
        ));
    }

    #[test]
    fn replayed_receipt_is_a_fault() {
        let body = b"payload";
        let hash = Hash::of(body);
        let receipt = receipt(node(1), node(2), 42, body.len() as u64);

        let mut book = RetrievalBook::new();
        assert!(matches!(
            book.confirm(hash, body, &receipt),
            RetrievalOutcome::Paid(_)
        ));
        // The same (responder, nonce) again must not pay twice.
        assert!(matches!(
            book.confirm(hash, body, &receipt),
            RetrievalOutcome::Fault(RetrievalFault::Duplicate { nonce: 42, .. })
        ));
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn self_dealing_is_dropped() {
        let peer = node(9);
        let body = b"self-served";
        let hash = Hash::of(body);
        // Same node on both sides — paying itself would mint OBOL from nothing.
        let receipt = receipt(peer, peer, 3, body.len() as u64);

        let mut book = RetrievalBook::new();
        assert!(matches!(
            book.confirm(hash, body, &receipt),
            RetrievalOutcome::SelfDealt
        ));
        assert!(book.is_empty(), "self-dealing must not settle a payout");
    }
}
