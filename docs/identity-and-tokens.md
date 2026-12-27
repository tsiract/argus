# Identity & the token — hash IDs vs. OBOL

**Question this answers:** *how do nodes generate their own hash IDs, like Bitcoin? And is
there a token they "mine"?*

## Two different machines

People conflate two unrelated things. Argus keeps them separate:

| | **Identity** | **Money** |
|---|---|---|
| What it is | a public key, named by its hash | a balance in the ledger |
| How you get it | generate a keypair (free) | *earn* it against verified work |
| Can you "mine" it | no — it's derived, not searched | no — mined is the wrong model |
| Analogy | a Bitcoin *address* | Bitcoin *UTXOs* |

## Identity: a key hash, no mining

A node's ID is the **hash of its public key** — self-certifying, unique, and free to create:

```
Ed25519 keypair  →  public_key (32 bytes)  →  NodeId = BLAKE3(public_key)
```

Implemented in [signer.rs](../crates/argus-net/src/signer.rs) and
[ids.rs](../crates/argus-core/src/ids.rs). The keypair is loaded/persisted at `key_path`
(`ARGUS_KEY_PATH`, default `./node.key`) by [keyfile.rs](../crates/argus-net/src/keyfile.rs):
a 32-byte seed drawn from OS entropy on first boot and reloaded thereafter, so a node's ID
(and the libp2p `PeerId` derived from the same seed) stay **stable across restarts**.

This is structurally the same idea as a Bitcoin address being `hash(pubkey)` — just BLAKE3
instead of hash160. Because the ID *is* the hash of the key that signs, **you cannot claim an
ID you don't hold the key for**; the [handshake](../crates/argus-net/src/handshake.rs) proves
it on every connection.

> **No mining.** Unlike Bitcoin, there is no search for a "special" ID. Any 32-byte seed yields
> a valid, unique identity.

## Sybil cost: a deliberately tiny proof-of-work

Identity is cheap to mint, so a network that values identity without costing it invites Sybils.
Argus prices two things ([ticket.rs](../crates/argus-reputation/src/ticket.rs)):

- **Registration PoW** — a fresh identity must find a nonce such that
  `BLAKE3(node_id ‖ nonce)` has ≥ **16 leading zero bits** (~65k hashes). Imperceptible for one
  honest node; a linear cost for a mass identity farm. This is the *only* Bitcoin-like
  "hash to exist" step in Argus — and it is deliberately modest.
- **Minimum stake to answer** — a hoster must hold at least `MIN_ANSWER_STAKE_MICRO`
  (**10 OBOL**) before its responses are admissible, so the identities that matter are
  slashable and carry skin in the game.

## The token: earned, not mined

**OBOL** is a protocol-native token ([token.rs](../crates/argus-econ/src/token.rs),
[economics.md](economics.md)):

- Fixed supply — `TOTAL_SUPPLY_MICRO = 1,000,000,000 OBOL` (`1 OBOL = 1_000_000 µOBOL`).
- Minted **only against verified physical work** — PoSt (storage), PoR (retrieval), PoC (crawl),
  and validator co-signing — settled once per epoch.
- Balances are ledger entries, not bearer tokens — the same shape as Bitcoin's UTXOs.

You **cannot** generate OBOL with an ID. There is no hashing race for coin; emission is bounded
by the supply cap and paid for *work that was proven*, not *hash power spent*.

If an Ethereum-tradeable token is ever wanted, that is an **ERC-20 wrapper / bridge** on top of
the native OBOL — a bolt-on, not part of the protocol, and Argus itself has no VM
([WHITEPAPER §10](../WHITEPAPER.md)).

## Status

| Piece | State |
|---|---|
| Ed25519 identity (sign / verify) | **Shipped** — [signer.rs](../crates/argus-net/src/signer.rs) |
| Signed handshake (identity bound to connection) | **Shipped** — [handshake.rs](../crates/argus-net/src/handshake.rs) |
| Registration PoW ticket | **Shipped** — [ticket.rs](../crates/argus-reputation/src/ticket.rs) |
| OBOL token, supply cap, emission | **Shipped** — [token.rs](../crates/argus-econ/src/token.rs) |
| Commit signatures *cryptographically verified* | **Not wired** — `verify_commit` checks signer IDs carry quorum, not the signature bytes ([consensus/lib.rs](../crates/argus-consensus/src/lib.rs)); tracked as [08 · P8](../plans/08-post-v1-priorities.md#p8--node-serving-loop--open-protocol-gaps) |

> **Docs reconciled.** [security.md](security.md) is the shipped-vs-designed scorecard; its
> §4/§7 now match this page (Ed25519, the handshake, the PoW ticket, and stake slashing all
> ship). The one piece still open on both pages is *commit-payload signature verification* —
> `verify_commit` checks that signer IDs carry quorum, not the signature bytes.
