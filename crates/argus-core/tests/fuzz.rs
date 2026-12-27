//! Fuzz-style robustness tests over `argus-core`'s **untrusted-input**
//! boundaries: peer-supplied wire messages and inclusion proofs.
//!
//! On these surfaces the only acceptable behaviour is to **fail closed, never
//! panic** — a panic is a remote denial-of-service. The harness is a
//! dependency-free, deterministic PRNG, so it runs on stable under the normal
//! `make test` gate: every run re-sprays the same inputs, and any panic becomes
//! a hard CI failure rather than a rare field crash.

use argus_core::crypto::{Hash, MerkleProof};
use argus_core::merkle::{MerkleTree, verify_inclusion};
use argus_core::wire::{
    Challenge, ChallengeResponse, CrawledDoc, Meter, Query, QueryResponse, Receipt, SnapshotCommit,
};

/// xorshift64* — a tiny deterministic PRNG, no dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn byte(&mut self) -> u8 {
        (self.next_u64() >> 33) as u8
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn hash(&mut self) -> Hash {
        let mut bytes = [0u8; 32];
        for chunk in bytes.chunks_mut(8) {
            chunk.copy_from_slice(&self.next_u64().to_le_bytes());
        }
        Hash(bytes)
    }
}

/// Run every wire decoder on one byte string. A decode error is fine; a panic
/// is not.
fn decode_everything(bytes: &[u8]) {
    let _ = serde_json::from_slice::<Query>(bytes);
    let _ = serde_json::from_slice::<QueryResponse>(bytes);
    let _ = serde_json::from_slice::<Receipt>(bytes);
    let _ = serde_json::from_slice::<Challenge>(bytes);
    let _ = serde_json::from_slice::<ChallengeResponse>(bytes);
    let _ = serde_json::from_slice::<CrawledDoc>(bytes);
    let _ = serde_json::from_slice::<SnapshotCommit>(bytes);
    let _ = serde_json::from_slice::<Meter>(bytes);
}

#[test]
fn decoders_never_panic_on_random_bytes() {
    let mut rng = Rng::new(0x00C0_FFEE);
    for _ in 0..4_000 {
        let len = rng.below(160);
        let bytes: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
        decode_everything(&bytes);
    }
}

#[test]
fn decoders_never_panic_on_mutated_valid_json() {
    let mut rng = Rng::new(0x0000_BEEF);
    let valid = serde_json::to_vec(&Query {
        terms: vec!["rust".into(), "search".into()],
        limit: 10,
        snapshot: Some(Hash([7; 32])),
        nonce: 42,
    })
    .expect("query encodes");

    for _ in 0..4_000 {
        let mut bytes = valid.clone();
        for _ in 0..=rng.below(4) {
            match rng.below(3) {
                0 => bytes.push(rng.byte()),
                1 if !bytes.is_empty() => {
                    let i = rng.below(bytes.len());
                    bytes[i] = rng.byte();
                }
                _ if !bytes.is_empty() => {
                    let i = rng.below(bytes.len());
                    bytes.remove(i);
                }
                _ => {}
            }
        }
        decode_everything(&bytes);
    }
}

#[test]
fn decoders_fail_closed_on_malformed_json() {
    // Structured-but-invalid inputs must be rejected, never silently coerced.
    for bad in [
        b"".as_slice(),
        b"null",
        b"{}",
        b"{\"terms\":[]}",
        b"{\"terms\":\"not-an-array\"}",
        b"{\"terms\":[],\"limit\":-1,\"snapshot\":null,\"nonce\":0}",
        b"{\"terms\":[],\"limit\":10,\"snapshot\":null,\"nonce\":0} trailing",
        &[0xff, 0xfe, 0xfd],
    ] {
        assert!(
            serde_json::from_slice::<Query>(bad).is_err(),
            "Query decoder accepted malformed input {bad:?}"
        );
    }
}

#[test]
fn merkle_verify_never_panics_on_arbitrary_proofs() {
    let mut rng = Rng::new(0x4D52_4B4C);
    for _ in 0..10_000 {
        let proof = MerkleProof {
            siblings: (0..rng.below(80)).map(|_| rng.hash()).collect(),
            path: rng.next_u64(),
        };
        // Must return a bool — even for a path wider than the sibling list.
        let _ = verify_inclusion(rng.hash(), rng.hash(), &proof);
    }
}

#[test]
fn merkle_verification_fails_closed_on_tampering() {
    let leaves: Vec<Hash> = (0..64u32).map(|i| Hash::of(&i.to_le_bytes())).collect();
    let tree = MerkleTree::new(leaves.clone());
    let root = tree.root();
    let proof = tree.proof(7).expect("leaf 7 has a proof");
    assert!(verify_inclusion(root, leaves[7], &proof));

    // Wrong leaf and wrong root both fail closed.
    assert!(!verify_inclusion(root, Hash::of(b"forged"), &proof));
    assert!(!verify_inclusion(Hash::of(b"root"), leaves[7], &proof));

    // A widened proof (extra sibling) fails closed rather than panicking.
    let mut widened = proof;
    widened.siblings.push(Hash::of(b"extra"));
    assert!(!verify_inclusion(root, leaves[7], &widened));

    // Out-of-range indices have no proof rather than panicking.
    assert!(tree.proof(tree.len()).is_none());
}
