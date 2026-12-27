//! Consumer prepay → storage subsidy: *"pay to keep this content alive."*
//!
//! Emission pays for *any* proven work; it cannot express "I want **this** site
//! to stay online." A consumer who depends on a specific shard can do better than
//! hoping a hoster keeps it: they **prepay** OBOL against that shard, and each
//! epoch a slice of the escrow is paid to the shard's storage providers. Demand
//! for a piece of content therefore funds the disk that holds it, directly and
//! without a market maker.
//!
//! Mechanics:
//! - [`PrepayBook::prepay`] escrows a consumer's funds into a per-shard pool and
//!   records how much of it should drip each epoch, and for how long.
//! - [`PrepayBook::drip`] pays the shard's holders their slice for one epoch. The
//!   slice is split by [`FeeSplit`] — most to the storage providers, the rest to
//!   the protocol.
//!
//! Two properties keep it honest. The escrow **mints nothing** — it only moves an
//! existing balance, so a prepay is demand, never inflation. And a drip is
//! **bounded** by what remains: once the pool is spent or expired it pays
//! nothing, so a consumer cannot run a subsidy on credit.

use std::collections::BTreeMap;

use argus_core::ArgusError;
use argus_core::Result;
use argus_core::ids::{NodeId, ShardId};
use argus_core::time::Epoch;

use crate::ledger::Ledger;
use crate::token::Obol;

/// Basis points of a drip paid to the shard's **storage providers**.
pub const STORAGE_SUBSIDY_BPS: u32 = 9_000;

/// Basis points of a drip paid to the **protocol** (treasury/validators).
pub const PROTOCOL_FEE_BPS: u32 = 1_000;

/// Basis points that make up 100%.
const BPS_DENOMINATOR: i64 = 10_000;

/// How a consumer's prepay drip is divided when it is paid out.
///
/// This is the *storage-vs-protocol* split of a prepay. (The separate
/// *storage-vs-retrieval* split of metered work is the rate card,
/// [`crate::meter::V1_RATES`].) The default sends 90% to the providers actually
/// holding the content and 10% to the protocol, so prepay is primarily an
/// incentive aimed at storage and only secondarily a fee.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeSplit {
    /// Share to storage providers, in basis points.
    pub storage_bps: u32,
    /// Share to the protocol, in basis points.
    pub protocol_bps: u32,
}

impl Default for FeeSplit {
    fn default() -> Self {
        Self {
            storage_bps: STORAGE_SUBSIDY_BPS,
            protocol_bps: PROTOCOL_FEE_BPS,
        }
    }
}

impl FeeSplit {
    /// The amount of `drip` that goes to storage providers.
    #[must_use]
    fn to_storage(self, drip: Obol) -> Obol {
        Obol(drip.0.saturating_mul(i64::from(self.storage_bps)) / BPS_DENOMINATOR)
    }

    /// The remainder of `drip` that goes to the protocol. Defined as the
    /// complement of [`FeeSplit::to_storage`] so the two always sum to `drip`.
    #[must_use]
    fn to_protocol(self, drip: Obol) -> Obol {
        drip.checked_sub(self.to_storage(drip))
            .unwrap_or(Obol::ZERO)
    }
}

/// A live prepay pool against one shard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrepayPool {
    /// Funds still escrowed for this shard.
    pub remaining: Obol,
    /// Amount to drip each epoch while funded.
    pub per_epoch: Obol,
    /// Last epoch the pool is valid (inclusive).
    pub expires: Epoch,
}

/// Holds consumers' storage prepayments and drips them to shard holders.
#[derive(Clone, Debug)]
pub struct PrepayBook {
    escrow: NodeId,
    protocol: NodeId,
    split: FeeSplit,
    pools: BTreeMap<ShardId, PrepayPool>,
}

impl PrepayBook {
    /// A book that escrows into `escrow` and sends the protocol cut to
    /// `protocol`, with the [`FeeSplit::default`] split.
    #[must_use]
    pub fn new(escrow: NodeId, protocol: NodeId) -> Self {
        Self {
            escrow,
            protocol,
            split: FeeSplit::default(),
            pools: BTreeMap::new(),
        }
    }

    /// As [`PrepayBook::new`], with an explicit split.
    #[must_use]
    pub fn with_split(escrow: NodeId, protocol: NodeId, split: FeeSplit) -> Self {
        Self {
            escrow,
            protocol,
            split,
            pools: BTreeMap::new(),
        }
    }

    /// The account holding escrowed prepayments.
    #[must_use]
    pub const fn escrow(&self) -> NodeId {
        self.escrow
    }

    /// The account receiving the protocol cut.
    #[must_use]
    pub const fn protocol(&self) -> NodeId {
        self.protocol
    }

    /// The pool for `shard`, if any consumer has prepaid against it.
    #[must_use]
    pub fn pool(&self, shard: ShardId) -> Option<PrepayPool> {
        self.pools.get(&shard).copied()
    }

    /// Total funds still escrowed across every shard.
    #[must_use]
    pub fn escrowed(&self) -> Obol {
        self.pools.values().fold(Obol::ZERO, |acc, p| {
            acc.checked_add(p.remaining).unwrap_or(acc)
        })
    }

    /// Prepay to keep `shard` alive: escrow `per_epoch × epochs` from `consumer`
    /// and drip `per_epoch` per epoch until `now + epochs`.
    ///
    /// Repeated prepays against the same shard **top up** the pool (the latest
    /// rate wins, the deadline extends). Returns the total escrowed.
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if `per_epoch` or `epochs` is zero, or on
    /// multiplication overflow; propagates a [`Ledger::transfer`] failure (an
    /// underfunded consumer is rejected).
    pub fn prepay(
        &mut self,
        ledger: &mut Ledger,
        consumer: NodeId,
        shard: ShardId,
        per_epoch: Obol,
        epochs: u64,
        now: Epoch,
    ) -> Result<Obol> {
        if per_epoch.0 <= 0 || epochs == 0 {
            return Err(ArgusError::Invariant(
                "prepay requires a positive rate and term",
            ));
        }
        let total = per_epoch
            .0
            .checked_mul(i64::try_from(epochs).unwrap_or(i64::MAX))
            .ok_or(ArgusError::Invariant("prepay total overflow"))?;
        let total = Obol(total);

        ledger.transfer(&consumer, &self.escrow, total)?;

        let entry = self.pools.entry(shard).or_insert(PrepayPool {
            remaining: Obol::ZERO,
            per_epoch,
            expires: now,
        });
        entry.remaining = entry
            .remaining
            .checked_add(total)
            .unwrap_or(entry.remaining);
        entry.per_epoch = per_epoch;
        entry.expires = entry.expires.max(now.advance(epochs));
        Ok(total)
    }

    /// Pay `shard`'s `holders` their slice of the prepay pool for `epoch`.
    ///
    /// Returns what each holder was credited. A shard with no pool, an expired
    /// pool, an exhausted pool, or no holders pays nothing.
    ///
    /// # Errors
    /// Propagates a [`Ledger::transfer`] failure. In practice this cannot fire:
    /// every payment is bounded by the escrow the book already holds.
    pub fn drip(
        &mut self,
        ledger: &mut Ledger,
        shard: ShardId,
        holders: &[NodeId],
        epoch: Epoch,
    ) -> Result<BTreeMap<NodeId, Obol>> {
        let mut paid = BTreeMap::new();
        let Some(pool) = self.pools.get_mut(&shard) else {
            return Ok(paid);
        };
        if epoch.0 > pool.expires.0 || pool.remaining.0 <= 0 || holders.is_empty() {
            return Ok(paid);
        }

        // Never drip more than the pool holds.
        let budget = Obol(pool.per_epoch.0.min(pool.remaining.0));
        let to_storage = self.split.to_storage(budget);
        let to_protocol = self.split.to_protocol(budget);

        // Split the storage slice evenly; the first holder absorbs the rounding
        // remainder so the shares sum *exactly* to the storage slice.
        let count = holders.len() as i64;
        let share = to_storage.0 / count;
        let remainder = to_storage.0 - share * count;
        for (i, holder) in holders.iter().enumerate() {
            let amount = if i == 0 { share + remainder } else { share };
            if amount > 0 {
                ledger.transfer(&self.escrow, holder, Obol(amount))?;
                paid.insert(*holder, Obol(amount));
            }
        }
        if to_protocol.0 > 0 {
            ledger.transfer(&self.escrow, &self.protocol, to_protocol)?;
        }

        pool.remaining = pool.remaining.checked_sub(budget).unwrap_or(Obol::ZERO);
        Ok(paid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::MICRO_PER_OBOL;

    fn node(n: u8) -> NodeId {
        NodeId(argus_core::crypto::Hash([n; 32]))
    }

    /// A book with a consumer funded with 1,000 OBOL.
    fn funded_book(consumer: NodeId) -> (PrepayBook, Ledger) {
        let mut ledger = Ledger::new();
        ledger.mint(&consumer, Obol::from_obol(1_000)).unwrap();
        let book = PrepayBook::new(node(200), node(201));
        (book, ledger)
    }

    #[test]
    fn prepay_escrows_and_drips_to_holders() {
        let consumer = node(1);
        let (mut book, mut ledger) = funded_book(consumer);
        let shard = ShardId(7);
        let holders = [node(10), node(11)];

        let total = book
            .prepay(
                &mut ledger,
                consumer,
                shard,
                Obol(100 * MICRO_PER_OBOL),
                4,
                Epoch(0),
            )
            .unwrap();
        assert_eq!(total, Obol::from_obol(400));
        assert_eq!(ledger.balance(&consumer), Obol::from_obol(600));
        assert_eq!(book.escrowed(), Obol::from_obol(400));

        let paid = book.drip(&mut ledger, shard, &holders, Epoch(0)).unwrap();
        // 100 OBOL/epoch: 90 to storage (45 each), 10 to the protocol.
        assert_eq!(paid[&node(10)], Obol::from_obol(45));
        assert_eq!(paid[&node(11)], Obol::from_obol(45));
        assert_eq!(ledger.balance(&node(10)), Obol::from_obol(45));
        assert_eq!(ledger.balance(&book.protocol()), Obol::from_obol(10));
        assert_eq!(book.pool(shard).unwrap().remaining, Obol::from_obol(300));
    }

    #[test]
    fn the_rounding_remainder_still_sums_to_the_storage_slice() {
        let consumer = node(1);
        let (mut book, mut ledger) = funded_book(consumer);
        let shard = ShardId(3);
        let holders = [node(10), node(11), node(12)];
        // 12 µOBOL/epoch → a 10 µOBOL storage slice that does not split evenly.
        book.prepay(&mut ledger, consumer, shard, Obol(12), 1, Epoch(0))
            .unwrap();

        let paid = book.drip(&mut ledger, shard, &holders, Epoch(0)).unwrap();
        let storage_total: i64 = paid.values().map(|v| v.0).sum();
        assert_eq!(storage_total, book.split.to_storage(Obol(12)).0);
        assert_eq!(
            storage_total, 10,
            "storage slice is 90% of the 12 µOBOL drip"
        );
        // The first holder absorbs the 1 µOBOL remainder.
        assert_eq!(paid[&node(10)], Obol(4));
        assert_eq!(paid[&node(11)], Obol(3));
        assert_eq!(paid[&node(12)], Obol(3));
    }

    #[test]
    fn a_drip_is_bounded_and_the_pool_expires() {
        let consumer = node(1);
        let (mut book, mut ledger) = funded_book(consumer);
        let shard = ShardId(1);
        let holders = [node(10)];

        // 50 OBOL/epoch for exactly one epoch.
        book.prepay(
            &mut ledger,
            consumer,
            shard,
            Obol(50 * MICRO_PER_OBOL),
            1,
            Epoch(0),
        )
        .unwrap();

        // Epoch 0 pays; the pool now expires at epoch 1.
        assert!(
            !book
                .drip(&mut ledger, shard, &holders, Epoch(0))
                .unwrap()
                .is_empty()
        );
        // Past the deadline: nothing, even though funds were prepaid.
        assert!(
            book.drip(&mut ledger, shard, &holders, Epoch(5))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn an_unfunded_consumer_cannot_prepay() {
        let (mut book, mut ledger) = funded_book(node(1));
        // node(2) holds nothing.
        let err = book.prepay(
            &mut ledger,
            node(2),
            ShardId(1),
            Obol(MICRO_PER_OBOL),
            1,
            Epoch(0),
        );
        assert!(matches!(err, Err(ArgusError::Invariant(_))));
        assert_eq!(book.escrowed(), Obol::ZERO);
    }

    #[test]
    fn topping_up_extends_the_deadline_and_the_balance() {
        let consumer = node(1);
        let (mut book, mut ledger) = funded_book(consumer);
        let shard = ShardId(9);
        book.prepay(
            &mut ledger,
            consumer,
            shard,
            Obol(10 * MICRO_PER_OBOL),
            2,
            Epoch(0),
        )
        .unwrap();
        book.prepay(
            &mut ledger,
            consumer,
            shard,
            Obol(10 * MICRO_PER_OBOL),
            5,
            Epoch(1),
        )
        .unwrap();

        let pool = book.pool(shard).unwrap();
        assert_eq!(pool.remaining, Obol::from_obol(70));
        assert_eq!(pool.expires, Epoch(6), "deadline is the furthest top-up");
    }
}
