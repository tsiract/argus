//! The genesis allocation: who holds OBOL at epoch 0.
//!
//! Emission ([`crate::token::epoch_emission`]) hands out OBOL over time, but a
//! network needs *some* liquid supply at the very first epoch — before a single
//! meter has been proven — or nobody can stake and nothing can settle. The
//! genesis allocation is that starting distribution: a fixed slice of the supply
//! minted once, at epoch 0, into a handful of **named buckets**.
//!
//! Only [`GENESIS_ALLOCATION_MICRO`] of the supply is allocated here; the rest is
//! left to emission. The buckets are a published document — their account is
//! derived from the bucket name, and [`GenesisAllocation::digest`] is the genesis
//! block hash — so every node can reproduce the same starting ledger from the
//! same record. It is the economic half of the network's genesis; the network
//! half (id, seeds, root snapshot) is the genesis record in `argus-net`.

use argus_core::Result;
use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use serde::{Deserialize, Serialize};

use crate::ledger::Ledger;
use crate::token::{MICRO_PER_OBOL, Obol};

/// Total OBOL minted by the genesis allocation: 20% of the fixed supply.
///
/// The remaining 80% is minted over time by [`crate::token::epoch_emission`],
/// which is capped at [`crate::token::TOTAL_SUPPLY_MICRO`]; the two can never
/// together exceed the cap because the cap check is enforced by
/// [`Ledger::mint`]. A modest genesis slice keeps the network liquid at epoch 0
/// without front-running the emission that is meant to reward work.
pub const GENESIS_ALLOCATION_MICRO: i64 = 200_000_000 * MICRO_PER_OBOL;

/// Basis points that make up 100% (the denominator for every bucket share).
const BPS_DENOMINATOR: u32 = 10_000;

/// A named bucket of the genesis allocation.
///
/// Each bucket has a fixed share (in basis points) of [`GENESIS_ALLOCATION_MICRO`]
/// and a deterministically-derived account, so the whole distribution is a pure
/// function of this enum — no key material or out-of-band list to trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GenesisBucket {
    /// Ecosystem / grants fund for community contributors and integrations.
    Community,
    /// Protocol treasury. Unallocated at genesis; spent only by future governance.
    Treasury,
    /// Founding validator stakes — the privileged Genesis committee.
    Validators,
    /// The testnet faucet reserve: liquid stake handed to early hosters.
    Faucet,
    /// Founders / early team.
    Founders,
}

impl GenesisBucket {
    /// Every bucket, in a stable (and thus digest-stable) order.
    pub const ALL: [Self; 5] = [
        Self::Community,
        Self::Treasury,
        Self::Validators,
        Self::Faucet,
        Self::Founders,
    ];

    /// The stable lowercase name used in the account derivation and in output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Community => "community",
            Self::Treasury => "treasury",
            Self::Validators => "validators",
            Self::Faucet => "faucet",
            Self::Founders => "founders",
        }
    }

    /// This bucket's share of the genesis allocation, in basis points
    /// (of `10_000`). The five shares sum to exactly `10_000`.
    #[must_use]
    pub const fn share_bps(self) -> u32 {
        match self {
            Self::Community => 3_500,
            Self::Treasury => 2_500,
            Self::Validators => 1_500,
            Self::Faucet => 2_000,
            Self::Founders => 500,
        }
    }

    /// The bucket's genesis amount, in micro-OBOL.
    #[must_use]
    pub const fn amount(self) -> Obol {
        // `GENESIS_ALLOCATION_MICRO` is a whole multiple of `10_000`, and the
        // shares sum to `10_000`, so every amount is exact — no rounding dust.
        Obol(GENESIS_ALLOCATION_MICRO / BPS_DENOMINATOR as i64 * self.share_bps() as i64)
    }

    /// The deterministic account that holds this bucket's genesis funds:
    /// `BLAKE3("argus-genesis:" ‖ name)`.
    ///
    /// Deriving the account from the name (rather than accepting a key) means the
    /// starting ledger is reproducible by anyone holding only the rule.
    #[must_use]
    pub fn account(self) -> NodeId {
        let mut buf = Vec::with_capacity(32);
        buf.extend_from_slice(b"argus-genesis:");
        buf.extend_from_slice(self.as_str().as_bytes());
        NodeId(Hash::of(&buf))
    }
}

/// The full genesis distribution: a bucket → amount table that sums to
/// [`GENESIS_ALLOCATION_MICRO`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenesisAllocation {
    buckets: Vec<(GenesisBucket, Obol)>,
}

impl Default for GenesisAllocation {
    /// The standard allocation: each bucket holding its [`GenesisBucket::amount`].
    fn default() -> Self {
        Self {
            buckets: GenesisBucket::ALL
                .into_iter()
                .map(|bucket| (bucket, bucket.amount()))
                .collect(),
        }
    }
}

impl GenesisAllocation {
    /// The standard genesis distribution.
    #[must_use]
    pub fn standard() -> Self {
        Self::default()
    }

    /// The bucket → amount table, in [`GenesisBucket::ALL`] order.
    #[must_use]
    pub fn buckets(&self) -> &[(GenesisBucket, Obol)] {
        &self.buckets
    }

    /// The amount allocated to `bucket`.
    #[must_use]
    pub fn amount(&self, bucket: GenesisBucket) -> Obol {
        self.buckets
            .iter()
            .find(|(b, _)| *b == bucket)
            .map(|(_, amount)| *amount)
            .unwrap_or(Obol::ZERO)
    }

    /// The total allocated across every bucket, in micro-OBOL.
    #[must_use]
    pub fn total(&self) -> Obol {
        self.buckets.iter().fold(Obol::ZERO, |acc, (_, amount)| {
            acc.checked_add(*amount).unwrap_or(acc)
        })
    }

    /// The account holding `bucket`'s funds (see [`GenesisBucket::account`]).
    #[must_use]
    pub fn account(&self, bucket: GenesisBucket) -> NodeId {
        bucket.account()
    }

    /// Mint the whole allocation into `ledger`, once, at epoch 0.
    ///
    /// # Errors
    /// Propagates a [`Ledger::mint`] failure. In practice this cannot fire for
    /// the standard allocation: 20% of the supply is well under the cap.
    pub fn apply(&self, ledger: &mut Ledger) -> Result<()> {
        for (bucket, amount) in &self.buckets {
            ledger.mint(&bucket.account(), *amount)?;
        }
        Ok(())
    }

    /// The genesis block hash: a digest over the bucket/amount table.
    ///
    /// Two nodes that agree on the allocation agree on this hash, which is what
    /// lets a client pin "the" genesis the same way it pins a chain id.
    #[must_use]
    pub fn digest(&self) -> Hash {
        let mut buf = Vec::with_capacity(32 * self.buckets.len() + 24);
        buf.extend_from_slice(b"argus-genesis-allocation");
        for (bucket, amount) in &self.buckets {
            buf.extend_from_slice(bucket.as_str().as_bytes());
            buf.push(0);
            buf.extend_from_slice(&amount.0.to_le_bytes());
        }
        Hash::of(&buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_sum_to_the_whole_and_match_the_total() {
        let allocation = GenesisAllocation::standard();
        let bps: u32 = GenesisBucket::ALL.iter().map(|b| b.share_bps()).sum();
        assert_eq!(bps, BPS_DENOMINATOR, "bucket shares must sum to 100%");
        assert_eq!(allocation.total(), Obol(GENESIS_ALLOCATION_MICRO));
    }

    #[test]
    fn applying_the_allocation_mints_exact_bucket_balances() {
        let allocation = GenesisAllocation::standard();
        let mut ledger = Ledger::new();
        allocation.apply(&mut ledger).unwrap();

        for bucket in GenesisBucket::ALL {
            assert_eq!(ledger.balance(&bucket.account()), bucket.amount());
        }
        assert_eq!(
            ledger.minted(),
            Obol(GENESIS_ALLOCATION_MICRO),
            "only the genesis slice is minted at epoch 0"
        );
        assert!(
            ledger.minted().0 < crate::token::TOTAL_SUPPLY_MICRO,
            "the rest of the supply is left to emission"
        );
    }

    #[test]
    fn accounts_are_distinct_and_name_derived() {
        let accounts: Vec<NodeId> = GenesisBucket::ALL.iter().map(|b| b.account()).collect();
        for (i, a) in accounts.iter().enumerate() {
            for b in &accounts[i + 1..] {
                assert_ne!(a, b, "bucket accounts must not collide");
            }
        }
        // Derivation is deterministic: the same bucket names the same account.
        assert_eq!(
            GenesisBucket::Faucet.account(),
            GenesisBucket::Faucet.account()
        );
    }

    #[test]
    fn the_digest_is_deterministic_and_binds_the_amounts() {
        let standard = GenesisAllocation::standard();
        assert_eq!(standard.digest(), GenesisAllocation::default().digest());

        // A tampered table yields a different genesis block.
        let tampered = GenesisAllocation {
            buckets: vec![(GenesisBucket::Community, Obol(GENESIS_ALLOCATION_MICRO))],
        };
        assert_ne!(standard.digest(), tampered.digest());
    }
}
