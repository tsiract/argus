//! Sybil resistance: a registration cost and a minimum stake to serve.
//!
//! Identity is cheap to mint, so a network that values identity without costing
//! it invites Sybils. Argus prices two things:
//!
//! 1. **Registration** costs a proof-of-work ticket ([`RegistrationTicket`]):
//!    a fresh identity must burn a little CPU to appear at all, so spinning up
//!    ten thousand masks is a *linear* cost rather than free. This is the same
//!    idea as a hashcash stamp, kept deliberately modest — it deters bulk
//!    identity creation without becoming a wall for honest newcomers.
//! 2. **Answering** costs stake ([`may_answer`]): a hoster must lock at least
//!    [`MIN_ANSWER_STAKE_MICRO`] before its responses are admissible, so the
//!    identities that matter (the ones handling queries) have real skin in the
//!    game and are slashable.

use argus_core::crypto::Hash;
use argus_core::ids::NodeId;

/// Minimum stake (micro-OBOL) a hoster must hold before it may answer queries.
///
/// `10 OBOL` — nominal, but non-zero: it makes every answering identity a
/// slashable one and raises the cost of a query-serving Sybil swarm.
pub const MIN_ANSWER_STAKE_MICRO: i64 = 10 * 1_000_000;

/// Default proof-of-work difficulty for registration, in leading zero bits.
///
/// 16 bits is an expected `2^16` (~65k) hashes — imperceptible for one honest
/// node, a real aggregate cost for a mass identity farm.
pub const DEFAULT_TICKET_DIFFICULTY_BITS: u32 = 16;

/// Lower bound on registration difficulty, in leading zero bits.
///
/// The **floor** that keeps registration feasible on a constrained device: at
/// 12 bits an honest node expects `2^12` (≈4k) hashes — a fraction of a second
/// even on a Raspberry Pi — so tuning difficulty upward never walls out a real
/// newcomer.
pub const MIN_TICKET_DIFFICULTY_BITS: u32 = 12;

/// Upper bound on registration difficulty, in leading zero bits.
///
/// The **ceiling** that prices out a mass-identity farm: at 24 bits each
/// identity costs `2^24` (≈16.7M) hashes, so minting ten thousand masks is
/// billions of hashes — a linear, and increasingly painful, cost. It stops
/// short of the point where a single honest registration becomes a wall.
pub const MAX_TICKET_DIFFICULTY_BITS: u32 = 24;

/// Whether `stake_micro` clears the minimum stake required to answer.
#[must_use]
pub fn may_answer(stake_micro: i64) -> bool {
    stake_micro >= MIN_ANSWER_STAKE_MICRO
}

/// Clamp a desired difficulty into the sustainable band
/// [`MIN_TICKET_DIFFICULTY_BITS`]`..=`[`MAX_TICKET_DIFFICULTY_BITS`].
///
/// This is the tuning contract. The network may raise difficulty as identity
/// creation accelerates, but never above the ceiling an honest node can still
/// clear, and never below the floor that makes the work free. Both ends are
/// load-bearing: the band is what lets "price out farms" and "let constrained
/// devices in" hold at once instead of one defeating the other.
#[must_use]
pub fn clamp_difficulty(bits: u32) -> u32 {
    bits.clamp(MIN_TICKET_DIFFICULTY_BITS, MAX_TICKET_DIFFICULTY_BITS)
}

/// The expected number of hashes to mint one ticket at `bits` difficulty —
/// `2^bits`, saturating at `u64::MAX` past the shift width.
#[must_use]
pub fn expected_work(bits: u32) -> u64 {
    1u64.checked_shl(bits).unwrap_or(u64::MAX)
}

/// A proof-of-work registration ticket binding an identity to expended work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistrationTicket {
    /// The identity being registered.
    pub node: NodeId,
    /// The nonce that satisfies the difficulty.
    pub nonce: u64,
}

impl RegistrationTicket {
    /// Mint a ticket for `node` at the given difficulty.
    ///
    /// Searches nonces until the ticket's hash has at least `difficulty_bits`
    /// leading zero bits. A difficulty of `0` is trivially satisfied by nonce
    /// `0`; in practice callers use at least [`DEFAULT_TICKET_DIFFICULTY_BITS`].
    #[must_use]
    pub fn mint(node: NodeId, difficulty_bits: u32) -> Self {
        let mut nonce = 0u64;
        while !Self::satisfies(node, nonce, difficulty_bits) {
            nonce = nonce.wrapping_add(1);
        }
        Self { node, nonce }
    }

    /// Whether this ticket meets the difficulty bar.
    #[must_use]
    pub fn verify(&self, difficulty_bits: u32) -> bool {
        Self::satisfies(self.node, self.nonce, difficulty_bits)
    }

    /// The ticket's work hash: `BLAKE3(node_id ‖ nonce)`.
    #[must_use]
    pub fn work_hash(node: NodeId, nonce: u64) -> Hash {
        let mut buf = Vec::with_capacity(40);
        buf.extend_from_slice(&node.0.0);
        buf.extend_from_slice(&nonce.to_le_bytes());
        Hash::of(&buf)
    }

    fn satisfies(node: NodeId, nonce: u64, difficulty_bits: u32) -> bool {
        leading_zero_bits(&Self::work_hash(node, nonce).0) >= difficulty_bits
    }
}

/// Count the leading zero bits of a 32-byte digest.
#[must_use]
pub fn leading_zero_bits(bytes: &[u8; 32]) -> u32 {
    let mut count = 0;
    for byte in bytes {
        if *byte == 0 {
            count += 8;
            continue;
        }
        count += byte.leading_zeros();
        break;
    }
    count
}

/// Whether an identity may register: it holds a ticket meeting `difficulty_bits`
/// **and** enough stake to answer.
#[must_use]
pub fn may_register(ticket: &RegistrationTicket, difficulty_bits: u32, stake_micro: i64) -> bool {
    ticket.verify(difficulty_bits) && may_answer(stake_micro)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    #[test]
    fn a_minted_ticket_verifies() {
        let ticket = RegistrationTicket::mint(node(1), 8);
        assert!(ticket.verify(8));
        assert!(leading_zero_bits(&RegistrationTicket::work_hash(node(1), ticket.nonce).0) >= 8);
    }

    #[test]
    fn a_wrong_nonce_fails() {
        let ticket = RegistrationTicket::mint(node(1), 12);
        let tampered = RegistrationTicket {
            nonce: ticket.nonce.wrapping_add(1),
            ..ticket
        };
        // One nonce over is overwhelmingly unlikely to still clear 12 bits.
        assert!(!tampered.verify(12));
    }

    #[test]
    fn a_higher_difficulty_rejects_a_weaker_ticket() {
        let ticket = RegistrationTicket::mint(node(2), 4);
        assert!(ticket.verify(4));
        // A 32-bit bar is not clearable by a 4-bit ticket (barring a 2^-28 fluke).
        assert!(!ticket.verify(32));
    }

    #[test]
    fn zero_difficulty_is_trivially_met() {
        let ticket = RegistrationTicket::mint(node(3), 0);
        assert_eq!(ticket.nonce, 0);
        assert!(ticket.verify(0));
    }

    #[test]
    fn answering_requires_minimum_stake() {
        assert!(!may_answer(0));
        assert!(!may_answer(MIN_ANSWER_STAKE_MICRO - 1));
        assert!(may_answer(MIN_ANSWER_STAKE_MICRO));
    }

    #[test]
    fn the_default_difficulty_sits_inside_the_sustainable_band() {
        const { assert!(MIN_TICKET_DIFFICULTY_BITS <= DEFAULT_TICKET_DIFFICULTY_BITS) };
        const { assert!(DEFAULT_TICKET_DIFFICULTY_BITS <= MAX_TICKET_DIFFICULTY_BITS) };
    }

    #[test]
    fn difficulty_is_clamped_to_the_band() {
        assert_eq!(clamp_difficulty(0), MIN_TICKET_DIFFICULTY_BITS);
        assert_eq!(clamp_difficulty(u32::MAX), MAX_TICKET_DIFFICULTY_BITS);
        assert_eq!(
            clamp_difficulty(DEFAULT_TICKET_DIFFICULTY_BITS),
            DEFAULT_TICKET_DIFFICULTY_BITS
        );
    }

    #[test]
    fn the_band_keeps_registration_feasible_but_prices_a_farm() {
        // The floor is clearable on a constrained device (thousands, not
        // millions, of hashes).
        assert!(expected_work(MIN_TICKET_DIFFICULTY_BITS) <= 1 << 12);
        // The ceiling costs a farm 2^(MAX-MIN)× the floor per identity.
        assert_eq!(
            expected_work(MAX_TICKET_DIFFICULTY_BITS) / expected_work(MIN_TICKET_DIFFICULTY_BITS),
            1u64 << (MAX_TICKET_DIFFICULTY_BITS - MIN_TICKET_DIFFICULTY_BITS),
        );
    }

    #[test]
    fn expected_work_saturates_past_the_shift_width() {
        assert_eq!(expected_work(0), 1);
        assert_eq!(expected_work(10), 1024);
        assert_eq!(expected_work(64), u64::MAX);
        assert_eq!(expected_work(u32::MAX), u64::MAX);
    }

    #[test]
    fn registration_needs_both_ticket_and_stake() {
        let ticket = RegistrationTicket::mint(node(4), 8);
        assert!(may_register(&ticket, 8, MIN_ANSWER_STAKE_MICRO));
        assert!(!may_register(&ticket, 8, 0));
        assert!(!may_register(&ticket, 32, MIN_ANSWER_STAKE_MICRO));
    }

    #[test]
    fn leading_zero_bits_counts_across_bytes() {
        assert_eq!(leading_zero_bits(&[0u8; 32]), 256);
        let mut b = [0u8; 32];
        b[0] = 0b0001_0000;
        assert_eq!(leading_zero_bits(&b), 3);
        b[0] = 0b1000_0000;
        assert_eq!(leading_zero_bits(&b), 0);
    }
}
