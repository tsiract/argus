//! Concrete Ed25519 identity behind the [`argus_core::crypto::Signer`] seam.
//!
//! `argus-core` keeps signatures abstract ([`Signer`](argus_core::crypto::Signer))
//! so it stays dependency-light and pure; this module supplies the production
//! scheme. A node's identity is the **BLAKE3 hash of its Ed25519 public key**,
//! so [`NodeId`] is bound to the key that signs — a peer cannot claim an
//! identity it does not hold the key for.
//!
//! Two types, deliberately split:
//! - [`Ed25519Signer`] — holds a secret seed; signs.
//! - [`Ed25519Verifier`] — holds only a public key; verifies. This is what a
//!   node keeps of its *peers*, so no secret ever needs to be duplicated.
//!
//! [`Signer`]: argus_core::crypto::Signer

use ed25519_dalek::{Signature, SigningKey, VerifyingKey};

use argus_core::crypto::{Hash, Signer as SignerTrait, Verifier as VerifierTrait};
use argus_core::ids::NodeId;

/// Bytes in an Ed25519 public key / secret seed.
pub const ED25519_KEY_BYTES: usize = 32;

/// Bytes in a detached Ed25519 signature.
pub const ED25519_SIGNATURE_BYTES: usize = 64;

/// An Ed25519 keypair: the signing half of a node's identity.
#[derive(Clone)]
pub struct Ed25519Signer {
    signing: SigningKey,
}

impl Ed25519Signer {
    /// Build a signer from a 32-byte secret seed (the deterministic key
    /// material; no RNG required, so keys are reproducible in tests).
    #[must_use]
    pub fn from_seed(seed: &[u8; ED25519_KEY_BYTES]) -> Self {
        Self {
            signing: SigningKey::from_bytes(seed),
        }
    }

    /// The 32-byte secret seed, for persistence.
    #[must_use]
    pub fn to_seed(&self) -> [u8; ED25519_KEY_BYTES] {
        self.signing.to_bytes()
    }

    /// The verify-only view of this identity.
    #[must_use]
    pub fn verifying_key(&self) -> Ed25519Verifier {
        Ed25519Verifier {
            key: self.signing.verifying_key(),
        }
    }

    /// The raw 32-byte public key.
    #[must_use]
    pub fn public_key_bytes(&self) -> [u8; ED25519_KEY_BYTES] {
        self.signing.verifying_key().to_bytes()
    }
}

impl SignerTrait for Ed25519Signer {
    fn sign(&self, message: &[u8]) -> Vec<u8> {
        use ed25519_dalek::Signer as _;
        self.signing.sign(message).to_bytes().to_vec()
    }

    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        self.verifying_key().verify(message, signature)
    }

    fn node_id(&self) -> NodeId {
        self.verifying_key().node_id()
    }
}

// A signer is also a verifier of its own signatures: admitting a document it
// crawled itself goes through the same verify path as admitting a peer's.
impl VerifierTrait for Ed25519Signer {
    fn node_id(&self) -> NodeId {
        SignerTrait::node_id(self)
    }

    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        SignerTrait::verify(self, message, signature)
    }
}

/// A verify-only Ed25519 identity — a peer's public key.
#[derive(Clone, Copy)]
pub struct Ed25519Verifier {
    key: VerifyingKey,
}

impl Ed25519Verifier {
    /// Build a verifier from a 32-byte public key.
    #[must_use]
    pub fn from_bytes(bytes: &[u8; ED25519_KEY_BYTES]) -> Option<Self> {
        VerifyingKey::from_bytes(bytes).ok().map(|key| Self { key })
    }

    /// The raw 32-byte public key.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; ED25519_KEY_BYTES] {
        self.key.to_bytes()
    }

    /// Verify a detached signature over `message` (strict, rejecting
    /// non-canonical encodings).
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(sig) = Signature::from_slice(signature) else {
            return false;
        };
        self.key.verify_strict(message, &sig).is_ok()
    }

    /// This verifier's network identity: the hash of its public key.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        NodeId(Hash::of(&self.key.to_bytes()))
    }
}

impl VerifierTrait for Ed25519Verifier {
    fn node_id(&self) -> NodeId {
        Ed25519Verifier::node_id(self)
    }

    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        Ed25519Verifier::verify(self, message, signature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::crypto::Signer;

    fn signer(seed: u8) -> Ed25519Signer {
        Ed25519Signer::from_seed(&[seed; 32])
    }

    #[test]
    fn a_signature_verifies_for_the_signer_and_its_public_key() {
        let signer = signer(1);
        let message = b"query nonce 42";
        let signature = signer.sign(message);
        assert_eq!(signature.len(), ED25519_SIGNATURE_BYTES);
        assert!(Signer::verify(&signer, message, &signature));
        assert!(signer.verifying_key().verify(message, &signature));
    }

    #[test]
    fn a_tampered_message_fails() {
        let signer = signer(2);
        let signature = signer.sign(b"original");
        assert!(!Signer::verify(&signer, b"tampered", &signature));
    }

    #[test]
    fn a_tampered_signature_fails() {
        let signer = signer(3);
        let mut signature = signer.sign(b"payload");
        signature[0] ^= 0xff;
        assert!(!Signer::verify(&signer, b"payload", &signature));
    }

    #[test]
    fn identity_is_bound_to_the_public_key() {
        let key = signer(4);
        let node_id = Signer::node_id(&key);
        // Rebuild the public half only and recover the same identity.
        let verifier = Ed25519Verifier::from_bytes(&key.public_key_bytes()).expect("valid key");
        assert_eq!(verifier.node_id(), node_id);
        // A different key yields a different identity.
        assert_ne!(Signer::node_id(&signer(5)), node_id);
    }

    #[test]
    fn seed_round_trips() {
        let signer = signer(6);
        let restored = Ed25519Signer::from_seed(&signer.to_seed());
        assert_eq!(Signer::node_id(&restored), Signer::node_id(&signer));
        assert_eq!(restored.public_key_bytes(), signer.public_key_bytes());
    }

    #[test]
    fn a_signature_is_not_valid_under_a_different_key() {
        let signature = signer(7).sign(b"msg");
        assert!(!Signer::verify(&signer(8), b"msg", &signature));
    }
}
