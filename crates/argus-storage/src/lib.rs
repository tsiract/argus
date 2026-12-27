//! # argus-storage
//!
//! Everything about *holding bytes and proving you hold them*. Seven concerns:
//!
//! 1. [`capacity`] — a hoster refuses writes it cannot afford. A full node
//!    returns [`argus_core::ArgusError::CapacityExceeded`] up front rather than
//!    silently dropping data; in the protocol this is a legitimate "I'm useless
//!    right now" signal that depresses the node's routing weight.
//! 2. [`cas`] — a content-addressed store: you name data by its BLAKE3 hash, and
//!    reads are verified against that hash, so a corrupt/lying hoster is caught.
//! 3. [`proofs`] — the Proof-of-* family: retrieval (PoR), storage-over-time
//!    (PoSt), and replication (PoRep). See `docs/protocols/` for the full spec.
//! 4. [`post`] — the PoSt **sweep**: each epoch, challenge every hoster's
//!    committed shard, verify the openings, and settle each reply into a
//!    [`argus_core::wire::Meter::StorageProven`] or a [`PostFault`] to slash.
//! 5. [`seal`] — PoRep **sealing**: derive a per-replica `tag` at store time
//!    (`tag_i = H(commitment ‖ replica_index ‖ hoster)`) and keep the
//!    `tag → root` map a validator checks a replica against; a tag reused
//!    across replicas is a [`seal::SharedTagFault`].
//! 6. [`por`] — PoR **settlement**: the consumer confirms a delivered retrieval
//!    (bytes match the promised hash) and it settles into a paid
//!    [`argus_core::wire::Meter::RetrievalServed`], with self-dealing dropped
//!    and replays caught.
//! 7. [`disk`] — the **durable** CAS: the same hash-verified contract as
//!    [`cas`], written to a sharded blob tree with atomic, crash-safe writes
//!    and a manifest, so storage survives a restart.
//!
//! Durability comes from [`erasure`]: every blob is split into data + parity
//! shards (Reed-Solomon), so losing any `parity` fraction of hosters does not
//! lose the blob.

pub mod capacity;
pub mod cas;
pub mod disk;
pub mod erasure;
pub mod por;
pub mod post;
pub mod proofs;
pub mod seal;

pub use capacity::CapacityGuard;
pub use cas::ContentStore;
pub use disk::DiskStore;
pub use erasure::ErasureConfig;
pub use por::{RetrievalBook, RetrievalFault, RetrievalOutcome};
pub use post::{PostConfig, PostFault, PostLoop, PostOutcome, ShardCommitment};
pub use seal::{Seal, SealRegistry, SharedTagFault, detect_shared_tag, seal_replicas, verify_seal};
