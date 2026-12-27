//! # argus-reputation
//!
//! Choosing *which hosters* answer a query is the mechanism that turns the
//! whole incentive design into behaviour. This crate provides:
//! - [`score`] — a reputation score from observed, hard-to-fake signals
//!   (availability, retrieval success, latency, proven faults, stake).
//! - [`select`] — a **stake-weighted** committee selector: not "top-N by score"
//!   (capturable) but a weighted lottery over the candidate pool, seeded per
//!   query. This is the "pick 15 hosters" step from the design, hardened.
//!
//! Selection is deliberately randomized *and* weight-biased: a handful of
//! cheaters cannot reliably self-select into every committee, but honest,
//! high-performing, well-staked hosters dominate over time.

pub mod score;
pub mod select;

pub use score::{NodeStats, ScoreWeights, reputation_score};
pub use select::{Candidate, select_committee};
