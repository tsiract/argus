//! # argus-reputation
//!
//! Choosing *which hosters* answer a query is the mechanism that turns the
//! whole incentive design into behaviour. This crate provides:
//! - [`score`] — a reputation score from observed, hard-to-fake signals
//!   (availability, retrieval success, latency, proven faults, stake).
//! - [`book`] — the per-epoch [`ReputationBook`] that persists those signals
//!   across epochs and decays them, so standing must be re-earned.
//! - [`select`] — a **stake-weighted** committee selector: not "top-N by score"
//!   (capturable) but a weighted lottery over the candidate pool, seeded per
//!   epoch. This is the "pick 15 hosters" step from the design, hardened.
//! - [`ticket`] — Sybil resistance: a proof-of-work registration ticket and a
//!   minimum stake to answer.
//!
//! Selection is deliberately randomized *and* weight-biased: a handful of
//! cheaters cannot reliably self-select into every committee, but honest,
//! high-performing, well-staked hosters dominate over time.

pub mod book;
pub mod score;
pub mod select;
pub mod ticket;

pub use book::{DEFAULT_DECAY, ReputationBook};
pub use score::{NodeStats, ScoreWeights, reputation_score};
pub use select::{Candidate, select_committee};
pub use ticket::{
    DEFAULT_TICKET_DIFFICULTY_BITS, MAX_TICKET_DIFFICULTY_BITS, MIN_ANSWER_STAKE_MICRO,
    MIN_TICKET_DIFFICULTY_BITS, RegistrationTicket, clamp_difficulty, expected_work,
    leading_zero_bits, may_answer, may_register,
};
