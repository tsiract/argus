//! # argus-core
//!
//! Shared primitives every Argus crate depends on: identity and content
//! identifiers, cryptographic hashing, the wire protocol vocabulary, node
//! configuration, and the unified error type.
//!
//! Design rules:
//! - **No I/O, no async, no runtime.** This crate is pure data + pure logic so
//!   it can be reused by the hoster, the query engine, and the API server alike.
//! - **Explicit over implicit.** IDs are newtypes, never bare arrays/strings.
//! - **Content-addressed by default.** Addressing content means hashing it; see
//!   [`crypto::Hash`].

pub mod config;
pub mod crypto;
pub mod error;
pub mod ids;
pub mod merkle;
pub mod time;
pub mod wire;

pub use crate::config::NodeConfig;
pub use crate::crypto::Hash;
pub use crate::error::{ArgusError, Result};
pub use crate::ids::{DocId, NodeId, ShardId, TermHash};
pub use crate::time::Epoch;

/// Protocol semantic version. Bump on any breaking wire change.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default number of hosters a query is fanned out to for cross-verification.
///
/// Fifteen is the target committee size: large enough that a small colluding
/// minority cannot swing a result, small enough to keep latency bounded.
/// Under [`crate::config::BootstrapPhase`] this shrinks with the network size.
pub const REPUTATION_COMMITTEE_SIZE: usize = 15;

/// Smallest viable quorum used while the network is still bootstrapping.
pub const BOOTSTRAP_MIN_COMMITTEE_SIZE: usize = 3;

/// Term-shard count on the canonical network: the index is partitioned by term
/// into this many shards (`ShardId = H(term) mod S`).
///
/// Frozen at `2^16` — exactly the `u16` id space of [`crate::ids::ShardId`], so
/// every shard id remains representable. Matches `WHITEPAPER.md §15` (`S = 2^16`)
/// and `§5.3`; the genesis record carries it so placement is globally agreed.
pub const MAINNET_SHARD_COUNT: u32 = 1 << 16;

/// Term-shard count on a throwaway local/dev network.
///
/// Deliberately tiny so a single box exercises many shards without the memory a
/// `2^16`-shard space would cost. Not part of the frozen mainnet parameter set.
pub const LOCAL_SHARD_COUNT: u32 = 16;
