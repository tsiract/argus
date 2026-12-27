//! P4 — bootstrapping the economy, end to end.
//!
//! The plan's "done when" for P4 is: *a fresh hoster can faucet stake, register,
//! and receive a first settlement.* This drives exactly that arc against the
//! real crates — the genesis allocation, the testnet faucet, staking, a
//! registration ticket, a proven meter, and an epoch settlement — plus the
//! consumer-prepay → storage-subsidy path.

use argus_consensus::EpochLoop;
use argus_core::config::{BootstrapPhase, MIN_STAKE_PER_PEER_MICRO};
use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::time::Epoch;
use argus_core::wire::Meter;
use argus_econ::faucet::{Faucet, FaucetConfig};
use argus_econ::genesis::{GenesisAllocation, GenesisBucket};
use argus_econ::meter::Rates;
use argus_econ::{Ledger, Obol, PrepayBook};
use argus_net::GenesisSpec;
use argus_reputation::ticket::{
    DEFAULT_TICKET_DIFFICULTY_BITS, MIN_ANSWER_STAKE_MICRO, RegistrationTicket, may_register,
};

fn node(n: u8) -> NodeId {
    NodeId(Hash([n; 32]))
}

/// The plan's "done when": faucet stake → register → first settlement.
#[test]
fn a_fresh_hoster_can_faucet_stake_register_and_receive_a_first_settlement() {
    let hoster = node(1);
    let mainnet_id = GenesisSpec::mainnet().network_id.0;
    let testnet_id = GenesisSpec::local("argus-testnet").network_id.0;

    // Epoch 0. The genesis allocation lays down the starting balances, funding
    // the Faucet bucket the faucet pays out of.
    let mut economy = EpochLoop::new(Epoch::GENESIS, BootstrapPhase::Genesis, Rates::v1());
    GenesisAllocation::standard()
        .apply(economy.ledger_mut())
        .unwrap();
    let mut faucet = Faucet::new(
        testnet_id,
        mainnet_id,
        GenesisBucket::Faucet.account(),
        FaucetConfig::default(),
    )
    .unwrap();

    // The fresh hoster has nothing — until it claims a drip.
    assert_eq!(economy.ledger().balance(&hoster), Obol::ZERO);
    let drip = faucet
        .claim(economy.ledger_mut(), hoster, Epoch::GENESIS)
        .unwrap();
    let held = economy.ledger().balance(&hoster);
    assert_eq!(held, drip, "the drip lands in the hoster's ledger");

    // It stakes the drip, clearing the per-peer join floor.
    economy.stake(hoster, held).unwrap();
    assert!(
        held.0 >= MIN_STAKE_PER_PEER_MICRO,
        "one drip must cover the stake floor a peer joins on"
    );
    assert!(economy.stakes().of(&hoster).0 >= MIN_ANSWER_STAKE_MICRO);

    // It registers: a proof-of-work ticket plus that stake passes the Sybil gate.
    let ticket = RegistrationTicket::mint(hoster, DEFAULT_TICKET_DIFFICULTY_BITS);
    assert!(may_register(
        &ticket,
        DEFAULT_TICKET_DIFFICULTY_BITS,
        economy.stakes().of(&hoster).0,
    ));

    // It proves a shard held this epoch, then the epoch settles.
    economy.record(
        hoster,
        &Meter::StorageProven {
            shard: ShardId(42),
            epoch: Epoch::GENESIS,
            bytes: 1_000_000,
        },
    );
    let settlement = economy.settle(&[]).unwrap();

    // First settlement: a positive credit, reflected in the ledger, with no slash.
    let credit = settlement.credit(&hoster);
    assert!(credit.0 > 0, "the hoster must receive a first settlement");
    assert_eq!(settlement.slashed(&hoster), Obol::ZERO);
    assert!(settlement.issued().0 > 0);
    assert_eq!(
        economy.ledger().balance(&hoster),
        held.checked_add(credit).unwrap(),
        "balance = faucet drip + first settlement"
    );
}

/// A consumer prepays to keep a shard alive; its holder is paid each epoch.
#[test]
fn a_consumer_prepay_subsidises_the_shards_holders() {
    let consumer = node(20);
    let holder = node(1);
    let shard = ShardId(42);

    let mut ledger = Ledger::new();
    ledger.mint(&consumer, Obol::from_obol(1_000)).unwrap();

    let mut book = PrepayBook::new(node(200), node(201));
    let total = book
        .prepay(
            &mut ledger,
            consumer,
            shard,
            Obol::from_obol(10),
            5,
            Epoch::GENESIS,
        )
        .unwrap();
    assert_eq!(total, Obol::from_obol(50), "10 OBOL/epoch × 5 epochs");

    // The holder of the shard is paid the storage slice of one epoch's drip.
    let paid = book
        .drip(&mut ledger, shard, &[holder], Epoch::GENESIS)
        .unwrap();
    assert_eq!(
        paid[&holder],
        Obol::from_obol(9),
        "90% of the drip reaches the holder; 10% is the protocol fee"
    );
    assert_eq!(ledger.balance(&holder), Obol::from_obol(9));
}
