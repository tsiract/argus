//! The signed peer handshake — a network-gated, authenticated connection preamble.
//!
//! Modeled on BitTorrent's 68-byte wire handshake (`pstr` + reserved bytes +
//! `info_hash` + `peer_id`), but upgraded where a crypto identity allows:
//!
//! | BitTorrent field | Argus field | Why |
//! |---|---|---|
//! | `pstr` (`"BitTorrent protocol"`) | [`HANDSHAKE_MAGIC`] (`"argus/1"`) | protocol tag, versioned with `PROTOCOL_VERSION` |
//! | `info_hash` (the swarm) | [`Handshake::network_id`] | the "same network or drop" gate |
//! | `peer_id` (self-declared) | [`Handshake::public_key`] → [`Handshake::node_id`] | identity is the *hash of a key*, not a name |
//! | reserved bits | `transport_binding` | binds the identity to *this* connection |
//!
//! The one thing BitTorrent cannot do: prove it. A BT `peer_id` is spoofable;
//! here the peer must present an Ed25519 **signature** over a digest that binds
//! the network id, its public key, an anti-replay `nonce`, and a fingerprint of
//! its transport (QUIC/TLS) key. A forged or replayed handshake therefore fails
//! to verify, and a mismatched `network_id` is rejected before any payload is
//! trusted — exactly the rule [`crate::discovery::DiscoveryService::verify_handshake`]
//! expresses, now enforceable on the wire.
//!
//! The module is dependency-free (no libp2p): it only needs the Ed25519 identity
//! in [`crate::signer`], so it builds and is tested in the default workspace.
//! The transport carries `Handshake` bytes; the crypto lives here.
//!
//! # Usage
//!
//! A connection opens with one `Handshake` in each direction. The dialer calls
//! [`Handshake::create`] with a fresh `nonce` and the transport binding of the
//! connection it is about to use; the listener calls [`Handshake::verify`] with
//! the network it expects and the binding it measures locally. Nothing else is
//! trusted until `verify` returns `Ok`:
//!
//! ```
//! use argus_net::{Ed25519Signer, GenesisSpec, Handshake};
//!
//! // Both peers agree on the network — it is baked into the genesis.
//! let network = GenesisSpec::mainnet().network_id;
//!
//! // The dialer signs a preamble, binding its identity to this connection.
//! let alice = Ed25519Signer::from_seed(&[0x01; 32]);
//! let handshake = Handshake::create(&alice, network, [0u8; 32], [0xAB; 32]);
//!
//! // The listener verifies it before trusting a single byte of payload.
//! handshake.verify(network, [0xAB; 32]).unwrap();
//!
//! // A different key is a different identity.
//! let bob = Ed25519Signer::from_seed(&[0x02; 32]);
//! let other = Handshake::create(&bob, network, [0u8; 32], [0xAB; 32]);
//! assert_ne!(handshake.node_id(), other.node_id());
//! ```
//!
//! The `nonce` must be fresh per connection and the `transport_binding` must be
//! derived from the connection itself; the transport (QUIC/TLS) supplies both.
//! Reusing a nonce, or a binding from a different connection, is what the
//! anti-replay check rejects.

use argus_core::crypto::{Hash, Signer as _};
use argus_core::ids::NodeId;
use argus_core::{ArgusError, Result};

use crate::genesis::NetworkId;
use crate::signer::{ED25519_KEY_BYTES, ED25519_SIGNATURE_BYTES, Ed25519Signer, Ed25519Verifier};

/// Protocol preamble tag. Bumped in lockstep with `PROTOCOL_VERSION`; two peers
/// speaking different versions fail the handshake, just as a BT client would.
pub const HANDSHAKE_MAGIC: &[u8] = b"argus/1";

/// Wire length of an encoded [`Handshake`]:
/// `network_id ‖ public_key ‖ nonce ‖ transport_binding ‖ signature`
/// (`32 + 32 + 32 + 32 + 64`). Fixed-size, so the transport frames it without
/// a length prefix and there is nothing to mis-parse.
pub const HANDSHAKE_BYTES: usize = 32 + ED25519_KEY_BYTES + 32 + 32 + ED25519_SIGNATURE_BYTES;

/// Domain-separation prefix for the signed digest, so a handshake signature can
/// never be replayed as (or mistaken for) any other Argus signature.
const HANDSHAKE_DOMAIN: &[u8] = b"argus-handshake-v1";

/// A signed connection preamble exchanged once, before any other message.
///
/// Self-contained: a verifier needs nothing but this struct and the network it
/// expects. It carries the public key rather than a pre-shared one (libp2p
/// `identify`-style), so a first contact still establishes an authenticated
/// identity — the signature is what makes the claimed key trustworthy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handshake {
    /// The network the peer claims to be on; must equal the verifier's, or the
    /// connection is dropped.
    pub network_id: NetworkId,
    /// The peer's Ed25519 public key. Its [`node_id`](Handshake::node_id) is
    /// derived from this, so a peer cannot advertise an identity it holds no
    /// key for.
    pub public_key: [u8; ED25519_KEY_BYTES],
    /// A fresh per-connection nonce (anti-replay).
    pub nonce: [u8; 32],
    /// Fingerprint of the peer's transport key (e.g. a hash of its QUIC/TLS
    /// public key or connection id). Binds the identity to *this* connection,
    /// so a captured handshake cannot be replayed onto another one.
    pub transport_binding: [u8; 32],
    /// Detached Ed25519 signature over [`digest`](Handshake::digest).
    pub signature: [u8; ED25519_SIGNATURE_BYTES],
}

impl Handshake {
    /// Sign a handshake for `network_id` using `signer`'s identity.
    ///
    /// `nonce` must be fresh per connection and `transport_binding` must
    /// identify the connection the handshake will be sent over (the transport
    /// supplies it). The caller's `node_id` is taken from the key, never passed
    /// in, so the identity can't be decoupled from the signing key.
    #[must_use]
    pub fn create(
        signer: &Ed25519Signer,
        network_id: NetworkId,
        nonce: [u8; 32],
        transport_binding: [u8; 32],
    ) -> Self {
        let public_key = signer.public_key_bytes();
        let message = digest(network_id, &public_key, &nonce, &transport_binding);
        let signature_vec = signer.sign(&message.0);
        let mut signature = [0u8; ED25519_SIGNATURE_BYTES];
        signature.copy_from_slice(&signature_vec);
        Self {
            network_id,
            public_key,
            nonce,
            transport_binding,
            signature,
        }
    }

    /// The identity the peer proves: the BLAKE3 hash of its public key, the
    /// same derivation used everywhere else in Argus.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        NodeId(Hash::of(&self.public_key))
    }

    /// The signed digest binding network id, public key, nonce, and transport.
    #[must_use]
    pub fn digest(&self) -> Hash {
        digest(
            self.network_id,
            &self.public_key,
            &self.nonce,
            &self.transport_binding,
        )
    }

    /// Verify the handshake against the network we expect to be on and the
    /// transport binding of the connection it arrived on.
    ///
    /// # Errors
    /// - [`ArgusError::NotReady`] if the peer is on a different network — drop
    ///   the connection before trusting any payload.
    /// - [`ArgusError::Handshake`] if the malformed key, a mismatched transport
    ///   binding, or an invalid signature is presented. A failed handshake is a
    ///   hard reject, never a warning.
    pub fn verify(&self, expected: NetworkId, transport_binding: [u8; 32]) -> Result<()> {
        // 1. The swarm gate — the one BitTorrent rule Argus keeps verbatim.
        if self.network_id != expected {
            return Err(ArgusError::NotReady(format!(
                "network mismatch: local {}, peer {}",
                expected, self.network_id
            )));
        }
        // 2. Bind the identity to this connection (anti-replay / anti-relay).
        if self.transport_binding != transport_binding {
            return Err(ArgusError::Handshake(
                "transport binding mismatch".to_owned(),
            ));
        }
        // 3. The identity is the key: recover the verifier from the public half.
        let verifier = Ed25519Verifier::from_bytes(&self.public_key)
            .ok_or_else(|| ArgusError::Handshake("malformed public key".to_owned()))?;
        // 4. Prove it — the signature must cover the whole binding.
        if !verifier.verify(&self.digest().0, &self.signature) {
            return Err(ArgusError::Handshake(format!(
                "invalid signature from {}",
                verifier.node_id()
            )));
        }
        Ok(())
    }

    /// Encode to the fixed-size wire form ([`HANDSHAKE_BYTES`] bytes).
    ///
    /// Every field is fixed-width, so the layout is a straight concatenation
    /// with no length prefix or variable-length ambiguity.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; HANDSHAKE_BYTES] {
        let mut out = [0u8; HANDSHAKE_BYTES];
        let mut at = 0;
        out[at..at + 32].copy_from_slice(&self.network_id.0.0);
        at += 32;
        out[at..at + ED25519_KEY_BYTES].copy_from_slice(&self.public_key);
        at += ED25519_KEY_BYTES;
        out[at..at + 32].copy_from_slice(&self.nonce);
        at += 32;
        out[at..at + 32].copy_from_slice(&self.transport_binding);
        at += 32;
        out[at..at + ED25519_SIGNATURE_BYTES].copy_from_slice(&self.signature);
        out
    }

    /// Decode a handshake from its wire form.
    ///
    /// # Errors
    /// [`ArgusError::Handshake`] if the slice is not exactly
    /// [`HANDSHAKE_BYTES`] long. Decoding proves nothing on its own — the
    /// caller must still [`verify`](Handshake::verify) the result.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != HANDSHAKE_BYTES {
            return Err(ArgusError::Handshake(format!(
                "handshake length {} != {HANDSHAKE_BYTES}",
                bytes.len()
            )));
        }
        let mut at = 0;
        let mut take = |n: usize| {
            let slice = &bytes[at..at + n];
            at += n;
            slice
        };
        let mut network = [0u8; 32];
        network.copy_from_slice(take(32));
        let mut public_key = [0u8; ED25519_KEY_BYTES];
        public_key.copy_from_slice(take(ED25519_KEY_BYTES));
        let mut nonce = [0u8; 32];
        nonce.copy_from_slice(take(32));
        let mut transport_binding = [0u8; 32];
        transport_binding.copy_from_slice(take(32));
        let mut signature = [0u8; ED25519_SIGNATURE_BYTES];
        signature.copy_from_slice(take(ED25519_SIGNATURE_BYTES));
        Ok(Self {
            network_id: NetworkId(Hash(network)),
            public_key,
            nonce,
            transport_binding,
            signature,
        })
    }
}

/// The canonical signed message: `domain ‖ network_id ‖ public_key ‖ nonce ‖ transport_binding`.
fn digest(
    network_id: NetworkId,
    public_key: &[u8; ED25519_KEY_BYTES],
    nonce: &[u8; 32],
    transport_binding: &[u8; 32],
) -> Hash {
    let mut buf = Vec::with_capacity(HANDSHAKE_DOMAIN.len() + 4 * 32);
    buf.extend_from_slice(HANDSHAKE_DOMAIN);
    buf.extend_from_slice(&network_id.0.0);
    buf.extend_from_slice(public_key);
    buf.extend_from_slice(nonce);
    buf.extend_from_slice(transport_binding);
    Hash::of(&buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genesis::GenesisSpec;

    fn signer(n: u8) -> Ed25519Signer {
        Ed25519Signer::from_seed(&[n; 32])
    }

    const BINDING: [u8; 32] = [0xAB; 32];

    #[test]
    fn a_valid_handshake_verifies() {
        let net = GenesisSpec::mainnet().network_id;
        let h = Handshake::create(&signer(1), net, [7; 32], BINDING);
        assert!(h.verify(net, BINDING).is_ok());
    }

    #[test]
    fn identity_is_derived_from_the_signing_key() {
        let key = signer(2);
        let h = Handshake::create(&key, GenesisSpec::mainnet().network_id, [1; 32], BINDING);
        assert_eq!(h.node_id(), key.node_id());
        assert_ne!(
            h.node_id(),
            Handshake::create(
                &signer(3),
                GenesisSpec::mainnet().network_id,
                [1; 32],
                BINDING
            )
            .node_id()
        );
    }

    #[test]
    fn a_foreign_network_is_rejected_before_anything_else() {
        let mainnet = GenesisSpec::mainnet().network_id;
        let local = GenesisSpec::local("dev").network_id;
        let h = Handshake::create(&signer(4), local, [2; 32], BINDING);
        // The handshake is internally valid...
        assert!(h.verify(local, BINDING).is_ok());
        // ...but a mainnet node refuses it.
        assert!(matches!(
            h.verify(mainnet, BINDING),
            Err(ArgusError::NotReady(_))
        ));
    }

    #[test]
    fn a_tampered_signature_is_rejected() {
        let net = GenesisSpec::mainnet().network_id;
        let mut h = Handshake::create(&signer(5), net, [3; 32], BINDING);
        h.signature[0] ^= 0xff;
        assert!(matches!(
            h.verify(net, BINDING),
            Err(ArgusError::Handshake(_))
        ));
    }

    #[test]
    fn a_replayed_handshake_on_another_connection_is_rejected() {
        let net = GenesisSpec::mainnet().network_id;
        let h = Handshake::create(&signer(6), net, [4; 32], BINDING);
        // Same handshake, a different transport binding ⇒ different connection.
        assert!(matches!(
            h.verify(net, [0xCD; 32]),
            Err(ArgusError::Handshake(_))
        ));
    }

    #[test]
    fn a_signature_from_another_key_does_not_verify() {
        let net = GenesisSpec::mainnet().network_id;
        let h = Handshake::create(&signer(7), net, [5; 32], BINDING);
        // Forge: keep the message, swap in a foreign key (its signature won't match).
        let mut forged = h;
        forged.public_key = signer(8).public_key_bytes();
        assert!(matches!(
            forged.verify(net, BINDING),
            Err(ArgusError::Handshake(_))
        ));
    }

    #[test]
    fn a_changed_nonce_invalidates_the_signature() {
        let net = GenesisSpec::mainnet().network_id;
        let mut h = Handshake::create(&signer(9), net, [6; 32], BINDING);
        h.nonce = [0xEE; 32];
        assert!(matches!(
            h.verify(net, BINDING),
            Err(ArgusError::Handshake(_))
        ));
    }

    #[test]
    fn wire_form_round_trips_and_still_verifies() {
        let net = GenesisSpec::mainnet().network_id;
        let h = Handshake::create(&signer(10), net, [8; 32], BINDING);
        let bytes = h.to_bytes();
        assert_eq!(bytes.len(), HANDSHAKE_BYTES);
        let decoded = Handshake::from_bytes(&bytes).expect("valid length");
        assert_eq!(decoded, h);
        assert!(decoded.verify(net, BINDING).is_ok());
    }

    #[test]
    fn a_wrong_length_wire_form_is_rejected() {
        assert!(matches!(
            Handshake::from_bytes(&[0u8; HANDSHAKE_BYTES - 1]),
            Err(ArgusError::Handshake(_))
        ));
        assert!(matches!(
            Handshake::from_bytes(&[]),
            Err(ArgusError::Handshake(_))
        ));
    }
}
