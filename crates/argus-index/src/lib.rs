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
//! - [`links`] — the content-anchored edge set (`content_hash → content_hash`)
//!   and its per-epoch Merkle commitment.
//! - [`tombstone`] — provable removal: retired content hashes and a membership
//!   proof against the committed set.
//! - [`placement`] — which hosters custody which shards, so a shard's root has
//!   a known, challengeable custodian.
//! - [`update`] — [`update::EpochIndex`] buffers incremental writes and applies
//!   them continuously or batched at epoch close.
//!
//! Memory note: postings are the RAM-heavy part at query time. A production
//! node memory-maps the postings files and lets the OS page cache serve hot
//! terms, so steady-state RAM tracks *working set*, not corpus size.

pub mod forward;
pub mod inverted;
pub mod links;
pub mod placement;
pub mod shard;
pub mod tombstone;
pub mod update;

pub use forward::{DocRecord, ForwardIndex};
pub use inverted::{InvertedIndex, Posting};
pub use links::LinkGraph;
pub use placement::{DEFAULT_REPLICAS_PER_SHARD, ShardPlacement};
pub use shard::ShardMap;
pub use tombstone::TombstoneSet;
pub use update::{EpochIndex, IndexUpdate, UpdateMode};
