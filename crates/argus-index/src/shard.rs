//! Deterministic term→shard placement via consistent hashing.

use std::collections::BTreeSet;

use argus_core::ids::{ShardId, TermHash};

/// Maps terms onto shards. Every node derives the same mapping from the same
/// `shard_count`, so routing needs no lookup table.
#[derive(Clone, Copy, Debug)]
pub struct ShardMap {
    shard_count: u16,
}

impl ShardMap {
    /// Create a map over `shard_count` shards (at least 1).
    #[must_use]
    pub fn new(shard_count: u16) -> Self {
        Self {
            shard_count: shard_count.max(1),
        }
    }

    /// Number of shards.
    #[must_use]
    pub const fn shard_count(&self) -> u16 {
        self.shard_count
    }

    /// Placement of a normalized term.
    #[must_use]
    pub fn shard_of(&self, normalized_term: &str) -> ShardId {
        ShardId::of_term(TermHash::of(normalized_term), self.shard_count)
    }

    /// The distinct shards a multi-term query touches — the scatter set.
    #[must_use]
    pub fn shards_for(&self, terms: &[String]) -> Vec<ShardId> {
        let set: BTreeSet<ShardId> = terms.iter().map(|t| self.shard_of(t)).collect();
        set.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_is_deterministic_and_in_range() {
        let map = ShardMap::new(16);
        let a = map.shard_of("rust");
        let b = map.shard_of("rust");
        assert_eq!(a, b);
        assert!(a.0 < 16);
    }
}
