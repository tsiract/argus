//! # argus-index
//!
//! The index is the searchable heart of Argus, and the part that must be
//! **sharded by term** so no single hoster holds the whole vocabulary.
//!
//! - [`shard`] — deterministic placement: a term hashes to exactly one shard,
//!   and every node computes the same placement without coordination.
//! - [`inverted`] — the postings lists themselves (`term -> [documents]`) plus
//!   a Merkle commitment per term so results can be proven.
//! - [`forward`] — documents and the link graph, used for provenance display
//!   and link-based (PageRank-like) re-ranking.
//!
//! Memory note: postings are the RAM-heavy part at query time. A production
//! node memory-maps the postings files and lets the OS page cache serve hot
//! terms, so steady-state RAM tracks *working set*, not corpus size.

pub mod forward;
pub mod inverted;
pub mod shard;

pub use forward::{DocRecord, ForwardIndex};
pub use inverted::{InvertedIndex, Posting};
pub use shard::ShardMap;
