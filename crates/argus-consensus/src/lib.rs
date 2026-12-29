//! # argus-consensus
//!
//! Argus deliberately does **not** need a general smart-contract chain. It needs
//! a small, purpose-built agreement layer over four things:
//! 1. the identity/stake registry,
//! 2. the per-epoch **index snapshot root**,
//! 3. verified **slashing** events, and
//! 4. **settlement** of metered work into balances.
//!
//! Design: a BFT committee (HotStuff/Tendermint-flavoured, single-slot finality)
//! co-signs one [`argus_core::wire::SnapshotCommit`] per epoch. The chain is a
//! "commit log", not a VM. Keeping it in-house honours the project's goal of not
//! renting external chains for core function.
//!
//! Cold-start note: in [`argus_core::config::BootstrapPhase::Genesis`] the
//! quorum is small and the initial validators are trusted seeds; the quorum
//! threshold and validator set widen as the network grows.

pub mod epoch;
pub mod round;
pub mod seeds;
pub mod snapshot;

pub use epoch::{EpochLoop, Fault, FaultKind, Settlement};
pub use round::{BftRound, BftSession, RoundOutcome, RoundState, leader_for};
pub use seeds::{SEED_PRIVILEGE_STAKE, SeedSet};
pub use snapshot::SnapshotBuilder;

use argus_core::crypto::Verifier;
use argus_core::ids::NodeId;
use argus_core::time::Epoch;
use argus_core::wire::SnapshotCommit;
use argus_core::{ArgusError, Result};

/// Fraction of committee stake required to finalize a commit — the quorum.
///
/// Frozen at **⅔** (`WHITEPAPER.md §15`): the classic BFT threshold that keeps a
/// minority (up to ⅓) from finalizing anything and guarantees two quorums
/// intersect in an honest validator. Pass it to [`Committee::new`].
pub const QUORUM_FRACTION: f64 = 2.0 / 3.0;

/// A validator's membership record.
#[derive(Clone, Copy, Debug)]
pub struct Validator {
    /// Validator identity.
    pub id: NodeId,
    /// Staked weight (in OBOL micro-units).
    pub stake: u64,
}

/// The consensus committee for the current epoch.
#[derive(Clone, Debug)]
pub struct Committee {
    /// Members, ordered by descending stake for leadership rotation.
    pub validators: Vec<Validator>,
    /// Fraction of stake required to finalize (e.g. 2/3).
    pub quorum_fraction: f64,
}

impl Committee {
    /// Build a committee, sorting members by descending stake.
    #[must_use]
    pub fn new(mut validators: Vec<Validator>, quorum_fraction: f64) -> Self {
        validators.sort_by_key(|v| std::cmp::Reverse(v.stake));
        Self {
            validators,
            quorum_fraction,
        }
    }

    /// Total staked weight.
    #[must_use]
    pub fn total_stake(&self) -> u64 {
        self.validators.iter().map(|v| v.stake).sum()
    }

    /// Stake required to reach quorum.
    #[must_use]
    pub fn quorum_stake(&self) -> u64 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let q = (self.total_stake() as f64 * self.quorum_fraction).ceil() as u64;
        q
    }

    /// Whether a set of signer ids carries quorum.
    #[must_use]
    pub fn has_quorum(&self, signers: &[NodeId]) -> bool {
        let signed: u64 = self
            .validators
            .iter()
            .filter(|v| signers.contains(&v.id))
            .map(|v| v.stake)
            .sum();
        signed >= self.quorum_stake()
    }

    /// Validate a signed snapshot commit against this committee.
    ///
    /// Two independent checks, both required:
    /// 1. the **signer ids** must carry quorum ([`has_quorum`](Self::has_quorum)), and
    /// 2. every signature must **cryptographically verify** over the commit
    ///    [`digest`](SnapshotCommit::digest) under the matching [`Verifier`] —
    ///    so a commit naming enough signer ids but carrying forged bytes is
    ///    rejected, not trusted.
    ///
    /// `verifiers` is the caller's registry of peer public keys; a signature
    /// from an id with no verifier is a hard failure (we cannot check it).
    ///
    /// # Errors
    /// [`ArgusError::InvalidProof`] if quorum is not met, a signer has no
    /// verifier, or any signature fails to verify over the digest.
    pub fn verify_commit(
        &self,
        commit: &SnapshotCommit,
        verifiers: &[&dyn Verifier],
    ) -> Result<()> {
        let signers: Vec<NodeId> = commit.signatures.iter().map(|(id, _)| *id).collect();
        if !self.has_quorum(&signers) {
            return Err(ArgusError::InvalidProof {
                subject: format!("snapshot {} lacks quorum", commit.epoch),
            });
        }
        let digest = commit.digest().0;
        for (id, signature) in &commit.signatures {
            let verifier = verifiers
                .iter()
                .find(|v| v.node_id() == *id)
                .ok_or_else(|| ArgusError::InvalidProof {
                    subject: format!("snapshot {}: no verifier for signer {id}", commit.epoch),
                })?;
            if !verifier.verify(&digest, signature) {
                return Err(ArgusError::InvalidProof {
                    subject: format!("snapshot {}: bad signature from {id}", commit.epoch),
                });
            }
        }
        Ok(())
    }
}

/// Ordering helper: is `epoch` current for this node?
#[must_use]
pub fn is_current(epoch: Epoch, current: Epoch) -> bool {
    epoch == current
}
