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
//!
//! The economic invariant: **work is paid only when provable**, and provable
//! misbehaviour is slashed. Stake is what makes the threat model "costly to
//! cheat" rather than "hope nobody cheats".

pub mod ledger;
pub mod meter;
pub mod staking;
pub mod token;

pub use ledger::Ledger;
pub use meter::{MeterBook, Payout};
pub use staking::StakeTable;
pub use token::Obol;
