//! PoRep **sealing**: derive a per-replica tag at store time and keep the
//! `tag → root` map a validator checks a replica against.
//!
//! The replication attack is "store once, claim N": a hoster keeps a single
//! physical copy of a blob and bills it as several distinct replicas. The seal
//! makes that provable rather than merely suspected:
//!
//! ```text
//!   store time                          verify time
//!  ┌──────────────────┐               ┌───────────────────────────────┐
//!  │ seal_replicas(    │               │ re-derive tag from public      │
//!  │   commitment, N,  │  ──tags──▶    │ inputs (commitment, replica,   │
//!  │   hoster)         │               │ hoster) and require the tag to │
//!  │  tag_i = H(c‖i‖h) │               │ have been *sealed* (in the map)│
//!  └──────────────────┘               └───────────────────────────────┘
//! ```
//!
//! Because `replica_index` enters the tag, replica `0` and replica `1` of the
//! same blob must carry **different** tags. A hoster that presents one tag for
//! two replicas is caught by [`detect_shared_tag`] — a provable fault the epoch
//! loop feeds to the stake table as a slash. The tag is a public function of
//! public inputs (see [`crate::proofs::replica_tag`]), so any validator can
//! re-derive it without holding the hoster's secret.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use argus_core::{ArgusError, Result};

use crate::proofs::replica_tag;

/// One sealed replica: the public inputs plus the tag they derive to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seal {
    /// Merkle root of the blob this replica commits to.
    pub commitment: Hash,
    /// Which replica this is (`0..N`) — the field that makes copies distinct.
    pub replica: u32,
    /// The hoster that sealed it.
    pub hoster: NodeId,
    /// `H(commitment ‖ replica ‖ hoster)`, re-derivable by any verifier.
    pub tag: Hash,
}

impl Seal {
    /// Derive the seal for replica `replica` of `commitment` under `hoster`.
    #[must_use]
    pub fn derive(commitment: Hash, replica: u32, hoster: NodeId) -> Self {
        Self {
            commitment,
            replica,
            hoster,
            tag: replica_tag(commitment, replica, hoster),
        }
    }
}

/// Seal `count` distinct replicas of `commitment` under `hoster` — the
/// store-time step. Each replica index yields a distinct tag.
#[must_use]
pub fn seal_replicas(commitment: Hash, count: u32, hoster: NodeId) -> Vec<Seal> {
    (0..count)
        .map(|replica| Seal::derive(commitment, replica, hoster))
        .collect()
}

/// A provable PoRep fault — a **slash candidate**: two replica indices answered
/// with the same tag, i.e. one physical copy claimed as several. The epoch loop
/// turns this into an econ-layer stake penalty; this layer only *detects* it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedTagFault {
    /// The blob whose replicas were inflated.
    pub commitment: Hash,
    /// The hoster that shared the tag.
    pub hoster: NodeId,
    /// The tag reused across replicas.
    pub tag: Hash,
    /// The two replica indices it was reused for.
    pub replicas: (u32, u32),
}

/// Detect a shared tag among a hoster's claimed [`Seal`]s: if two distinct
/// replica indices carry the same tag, the hoster stored one copy and claimed
/// more — a slashable fault. Returns the first such collision, if any.
#[must_use]
pub fn detect_shared_tag(seals: &[Seal]) -> Option<SharedTagFault> {
    let mut seen: BTreeMap<Hash, u32> = BTreeMap::new();
    for seal in seals {
        match seen.get(&seal.tag) {
            Some(&prev) if prev != seal.replica => {
                return Some(SharedTagFault {
                    commitment: seal.commitment,
                    hoster: seal.hoster,
                    tag: seal.tag,
                    replicas: (prev, seal.replica),
                });
            }
            Some(_) => {}
            None => {
                seen.insert(seal.tag, seal.replica);
            }
        }
    }
    None
}

/// The persisted `tag → seal` map a node keeps for the replicas it sealed.
///
/// This is the store-time record a validator checks a presented tag against: a
/// tag that maps to a different commitment — or was never sealed at all — does
/// not count. In a production node the `BTreeMap` is a disk-backed index; the
/// contract is identical.
#[derive(Clone, Debug, Default)]
pub struct SealRegistry {
    seals: BTreeMap<Hash, Seal>,
}

impl SealRegistry {
    /// Create an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a sealed replica, keyed by its tag.
    ///
    /// # Errors
    /// [`ArgusError::InvalidProof`] if `seal.tag` is already bound to a
    /// *different* replica, commitment, or hoster — the shared-tag fault,
    /// caught at seal time so it can never enter the map.
    pub fn record(&mut self, seal: Seal) -> Result<()> {
        if let Some(existing) = self.seals.get(&seal.tag)
            && *existing != seal
        {
            return Err(ArgusError::InvalidProof {
                subject: "PoRep shared tag reused across replicas".into(),
            });
        }
        self.seals.insert(seal.tag, seal);
        Ok(())
    }

    /// The replica sealed under `tag`, if any.
    #[must_use]
    pub fn get(&self, tag: &Hash) -> Option<&Seal> {
        self.seals.get(tag)
    }

    /// The commitment `tag` was sealed against, if known.
    #[must_use]
    pub fn root_of(&self, tag: &Hash) -> Option<Hash> {
        self.seals.get(tag).map(|seal| seal.commitment)
    }

    /// Whether `tag` was sealed for `commitment`.
    #[must_use]
    pub fn proves(&self, tag: &Hash, commitment: Hash) -> bool {
        self.seals
            .get(tag)
            .is_some_and(|seal| seal.commitment == commitment)
    }

    /// Number of distinct tags recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.seals.len()
    }

    /// Whether no replica has been sealed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seals.is_empty()
    }
}

/// Verify a presented seal: its tag must equal the tag its public inputs
/// derive to, and the registry must already hold it (proof it was sealed).
///
/// # Errors
/// [`ArgusError::InvalidProof`] if the tag does not match the public inputs or
/// was never sealed.
pub fn verify_seal(registry: &SealRegistry, seal: &Seal) -> Result<()> {
    let expected = replica_tag(seal.commitment, seal.replica, seal.hoster);
    if expected != seal.tag {
        return Err(ArgusError::InvalidProof {
            subject: "PoRep tag does not match its replica".into(),
        });
    }
    if !registry.proves(&seal.tag, seal.commitment) {
        return Err(ArgusError::InvalidProof {
            subject: "PoRep tag was never sealed".into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    fn root(tag: &[u8]) -> Hash {
        Hash::of(tag)
    }

    #[test]
    fn distinct_replicas_get_distinct_tags() {
        let seals = seal_replicas(root(b"blob"), 4, node(1));
        assert_eq!(seals.len(), 4);
        let tags: BTreeMap<Hash, u32> = seals.iter().map(|s| (s.tag, s.replica)).collect();
        assert_eq!(tags.len(), 4, "each replica must have its own tag");
        // No shared-tag fault on an honest multi-replica seal.
        assert!(detect_shared_tag(&seals).is_none());
    }

    #[test]
    fn tag_binds_commitment_and_hoster() {
        let a = node(1);
        let b = node(2);
        let c0 = root(b"blob-0");
        let c1 = root(b"blob-1");

        // Same replica index, different commitment → different tag.
        assert_ne!(
            Seal::derive(c0, 0, a).tag,
            Seal::derive(c1, 0, a).tag,
            "commitment must enter the tag"
        );
        // Same commitment and replica, different hoster → different tag.
        assert_ne!(
            Seal::derive(c0, 0, a).tag,
            Seal::derive(c0, 0, b).tag,
            "hoster must enter the tag"
        );
    }

    #[test]
    fn shared_tag_is_detected() {
        let a = node(1);
        let commitment = root(b"blob");
        // One physical copy: the hoster reuses replica 0's tag for replica 1.
        let honest = Seal::derive(commitment, 0, a);
        let forged = Seal {
            replica: 1,
            ..honest
        };
        let fault = detect_shared_tag(&[honest, forged]).expect("shared tag must be caught");
        assert_eq!(fault.hoster, a);
        assert_eq!(fault.commitment, commitment);
        assert_eq!(fault.replicas, (0, 1));
    }

    #[test]
    fn registry_rejects_a_reused_tag() {
        let a = node(1);
        let commitment = root(b"blob");
        let mut registry = SealRegistry::new();

        registry.record(Seal::derive(commitment, 0, a)).unwrap();
        // Reusing replica 0's tag for replica 1 must be refused.
        let forged = Seal {
            replica: 1,
            ..Seal::derive(commitment, 0, a)
        };
        assert!(matches!(
            registry.record(forged),
            Err(ArgusError::InvalidProof { .. })
        ));
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn honest_replicas_all_verify_and_are_rejected_when_unsealed() {
        let a = node(1);
        let commitment = root(b"blob");
        let mut registry = SealRegistry::new();

        let seals = seal_replicas(commitment, 3, a);
        for seal in &seals {
            registry.record(*seal).unwrap();
            assert!(verify_seal(&registry, seal).is_ok());
            assert_eq!(registry.root_of(&seal.tag), Some(commitment));
        }

        // A tag with the right shape but never sealed is rejected.
        let unsealed = Seal::derive(root(b"other"), 0, a);
        assert!(verify_seal(&registry, &unsealed).is_err());
        // A tampered tag is rejected even if it is in the map's shape.
        let tampered = Seal {
            tag: root(b"forged"),
            ..seals[0]
        };
        assert!(verify_seal(&registry, &tampered).is_err());
    }
}
