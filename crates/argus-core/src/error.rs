//! Unified error type and result alias.

use thiserror::Error;

use crate::ids::{DocId, NodeId};

/// The single error type surfaced across the Argus workspace.
#[derive(Debug, Error)]
pub enum ArgusError {
    /// Underlying I/O failure.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    /// Serialization / deserialization failure.
    #[error("codec: {0}")]
    Codec(String),

    /// A content hash did not match the bytes that were promised.
    #[error("content hash mismatch: expected {expected}, got {actual}")]
    HashMismatch {
        /// Hash the requester expected.
        expected: String,
        /// Hash actually computed over the returned bytes.
        actual: String,
    },

    /// A Merkle / inclusion proof failed to verify.
    #[error("invalid proof for {subject}")]
    InvalidProof {
        /// Human-readable subject of the proof (shard, document, challenge...).
        subject: String,
    },

    /// The referenced document is unknown to this node.
    #[error("unknown document {0}")]
    UnknownDocument(DocId),

    /// The referenced peer is unknown or unreachable.
    #[error("unknown peer {0}")]
    UnknownPeer(NodeId),

    /// The node is out of storage capacity and refuses to accept new data.
    #[error("storage capacity exceeded: need {needed} bytes, have {available}")]
    CapacityExceeded {
        /// Bytes required to satisfy the request.
        needed: u64,
        /// Bytes currently free.
        available: u64,
    },

    /// Erasure coding failed: an invalid layout, or too few shards gathered to
    /// rebuild the original blob.
    #[error("erasure: {0}")]
    Erasure(String),

    /// A peer submitted a claim (storage/retrieval/crawl) that could not be
    /// proven, so it is treated as a provable fault for slashing purposes.
    #[error("unproven claim from {peer}: {claim}")]
    UnprovenClaim {
        /// The peer that made the claim.
        peer: NodeId,
        /// A short description of the claim that failed.
        claim: String,
    },

    /// The node is not yet bootstrapped / has no peers to talk to.
    #[error("network not ready: {0}")]
    NotReady(String),

    /// A peer's connection handshake was rejected: a bad signature, an
    /// identity that does not match its key, or a message bound to a different
    /// connection. The connection must be dropped before any payload is trusted.
    #[error("handshake rejected: {0}")]
    Handshake(String),

    /// A requested protocol feature is not enabled in this build.
    #[error("feature disabled: {0}")]
    FeatureDisabled(&'static str),

    /// Catch-all for logic invariants that should never be violated.
    #[error("internal invariant violated: {0}")]
    Invariant(&'static str),
}

/// Convenient result alias used throughout the workspace.
pub type Result<T, E = ArgusError> = std::result::Result<T, E>;
