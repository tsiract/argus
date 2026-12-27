//! # argus-econ
//!
//! The token economy. Argus's native token is **OBOL**, named for the coin
//! placed with the dead to pay passage — a fitting name for the unit that pays
//! for *passage of data*.
//!
//! Modules:
//! - [`token`] — fixed-supply [`token::Obol`] accounting in micro-units.
//! - [`ledger`] — account balances and transfers.
//! - [`staking`] — hoster/validator stakes and slashing.
//! - [`meter`] — turning metered work (PoSt drips, served retrievals) into payouts.
//! - [`genesis`] — the epoch-0 allocation (who holds what before any work is proven).
//! - [`faucet`] — a testnet-only drip to stake early hosters/validators.
//! - [`subsidy`] — consumer prepay that pays to keep a specific shard alive.
//! - [`rewards`] — a hoster's earnings (projected vs. settled) and health view.
//!
//! The economic invariant: **work is paid only when provable**, and provable
//! misbehaviour is slashed. Stake is what makes the threat model "costly to
//! cheat" rather than "hope nobody cheats".

pub mod faucet;
pub mod genesis;
pub mod ledger;
pub mod meter;
pub mod rewards;
pub mod staking;
pub mod subsidy;
pub mod token;

pub use faucet::{Faucet, FaucetConfig};
pub use genesis::{GenesisAllocation, GenesisBucket};
pub use ledger::Ledger;
pub use meter::{MeterBook, Payout, Rates};
pub use rewards::{HosterHealth, HosterReport, HosterRewards};
pub use staking::StakeTable;
pub use subsidy::{FeeSplit, PrepayBook};
pub use token::Obol;
