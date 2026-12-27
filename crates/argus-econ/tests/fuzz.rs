//! Fuzz-style robustness tests over the ledger's arithmetic boundary.
//!
//! Amounts arriving from the wire are attacker-chosen, so every ledger
//! operation must be **total**: it either succeeds or returns an error, but it
//! must never panic (no debug-overflow, no underflow) and must never break the
//! economic invariants — no negative balance, never more minted than the fixed
//! supply, and balances that always reconcile with the minted total.
//!
//! Deterministic and dependency-free, so it runs under the normal `make test`
//! gate on stable.

use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use argus_econ::ledger::Ledger;
use argus_econ::token::{MICRO_PER_OBOL, Obol, TOTAL_SUPPLY_MICRO};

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

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    /// An amount spanning the whole `i64` range, plus realistic magnitudes, so
    /// negative, overflow, and near-cap paths are all exercised.
    fn amount(&mut self) -> Obol {
        match self.below(7) {
            0 => Obol(0),
            1 => Obol((self.below(1_000) as i64) * MICRO_PER_OBOL),
            2 => Obol(-1),
            3 => Obol(i64::MIN),
            4 => Obol(i64::MAX),
            5 => Obol(TOTAL_SUPPLY_MICRO),
            _ => Obol(self.next_u64() as i64),
        }
    }
}

const ACCOUNTS: usize = 8;

fn node(n: usize) -> NodeId {
    let mut bytes = [0u8; 32];
    bytes[0] = n as u8;
    NodeId(Hash(bytes))
}

/// Assert every economic invariant the *validated* ledger operations promise.
fn check_invariants(ledger: &Ledger, tag: &str) {
    let mut sum: i64 = 0;
    for n in 0..ACCOUNTS {
        let balance = ledger.balance(&node(n)).0;
        assert!(balance >= 0, "{tag}: negative balance {balance}");
        sum += balance;
    }
    let minted = ledger.minted().0;
    assert!(minted >= 0, "{tag}: negative minted {minted}");
    assert!(
        minted <= TOTAL_SUPPLY_MICRO,
        "{tag}: minted {minted} exceeds the supply cap"
    );
    assert_eq!(
        sum,
        ledger.total_balances().0,
        "{tag}: balance sum disagrees with total_balances"
    );
    // Mint raises both sides equally, transfer moves them, burn lowers both:
    // circulating balance can never exceed what has been minted.
    assert!(
        sum <= minted,
        "{tag}: balances {sum} exceed minted {minted}"
    );
}

#[test]
fn validated_ops_never_panic_and_hold_invariants() {
    let mut rng = Rng::new(0x0000_1ED6);
    let mut ledger = Ledger::new();

    for step in 0..50_000 {
        let a = node(rng.below(ACCOUNTS));
        let b = node(rng.below(ACCOUNTS));
        let amount = rng.amount();
        // Every op may legitimately reject (negative, overdraft, cap); none may
        // panic, and none may corrupt the invariants.
        match rng.below(3) {
            0 => {
                let _ = ledger.mint(&a, amount);
            }
            1 => {
                let _ = ledger.transfer(&a, &b, amount);
            }
            _ => {
                let _ = ledger.burn(&a, amount);
            }
        }
        check_invariants(&ledger, &format!("step {step}"));
    }
}

#[test]
fn negative_amounts_are_rejected() {
    let mut ledger = Ledger::new();
    ledger.mint(&node(0), Obol::from_obol(1_000)).unwrap();
    for amount in [Obol(-1), Obol(i64::MIN)] {
        assert!(
            ledger.mint(&node(0), amount).is_err(),
            "mint accepted {amount:?}"
        );
        assert!(
            ledger.credit(&node(0), amount).is_err(),
            "credit accepted {amount:?}"
        );
        assert!(
            ledger.transfer(&node(0), &node(1), amount).is_err(),
            "transfer accepted {amount:?}"
        );
        assert!(
            ledger.burn(&node(0), amount).is_err(),
            "burn accepted {amount:?}"
        );
    }
    // The rejected operations left the ledger untouched.
    assert_eq!(ledger.balance(&node(0)), Obol::from_obol(1_000));
    assert_eq!(ledger.minted(), Obol::from_obol(1_000));
}

#[test]
fn credit_never_panics_on_arbitrary_amounts() {
    // `credit` is a low-level primitive; a hostile amount must not panic it.
    let mut rng = Rng::new(0x0000_C0DE);
    let mut ledger = Ledger::new();
    for _ in 0..20_000 {
        let _ = ledger.credit(&node(rng.below(ACCOUNTS)), rng.amount());
    }
}
