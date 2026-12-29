#!/usr/bin/env bash
# Argus devnet — a live PoSt slash with two real binaries over QUIC.
#
#   scripts/devnet-slash.sh          # hoster + validator; asserts the validator slashes the hoster
#   make devnet-slash                # the same, via the Makefile
#
# Node B is a hoster: it holds shard 0 (256 leaves) and answers PoSt challenges
# over QUIC. Node A is a validator that holds a commitment for shard 0 against a
# root B does NOT have, so B's openings fail and A slashes B's whole stake. The
# script fails if A does not slash B, or if B is unreachable. Both are torn down
# on exit.

set -euo pipefail

BIN="${ARGUS_DEVNET_BIN:-target/debug/argus-node}"
NET="${ARGUS_DEVNET_SLASH_NET:-argus-slash-devnet}"
PORT_HOSTER="${ARGUS_DEVNET_SLASH_PORT_HOSTER:-42301}"
PORT_VALIDATOR="${ARGUS_DEVNET_SLASH_PORT_VALIDATOR:-42302}"
WAIT_SECS="${ARGUS_DEVNET_SLASH_WAIT_SECS:-40}"
# A root that does not match the hoster's tree, so the PoSt must fail and the
# hoster must be slashed. 64 hex zeros.
WRONG_ROOT="0000000000000000000000000000000000000000000000000000000000000000"

strip_ansi() { sed $'s/\x1b\[[0-9;]*m//g'; }

cd "$(dirname "$0")/.."

if [[ ! -x "$BIN" ]]; then
  echo "building argus-node (--features libp2p) …"
  cargo build -p argus-node --features libp2p || exit 1
fi

LOG_DIR="$(mktemp -d)"
KH="$LOG_DIR/hoster.key"
KV="$LOG_DIR/validator.key"
LH="$LOG_DIR/hoster.log"
LA="$LOG_DIR/validator.log"
printf '%064d' 30 > "$KH"
printf '%064d' 40 > "$KV"

cleanup() {
  for p in "${pids[@]:-}"; do
    [[ -n "${p:-}" ]] && kill "$p" 2>/dev/null || true
  done
  wait 2>/dev/null || true
  rm -rf "$LOG_DIR"
}
trap cleanup EXIT INT TERM
pids=()

# Node B: the hoster. Holds shard 0 so it can answer PoSt challenges.
"$BIN" \
  --role hoster \
  --network "$NET" \
  --listen "/ip4/127.0.0.1/udp/$PORT_HOSTER/quic-v1" \
  --key-path "$KH" \
  --hold-shard 0 \
  >"$LH" 2>&1 &
pids+=($!)

# Ask B for its full 64-hex node id (for the validator's commitment).
HOSTER_ID=$("$BIN" --print-node-id --key-path "$KH" 2>/dev/null | tail -1)
if ! [[ "$HOSTER_ID" =~ ^[0-9a-f]{64}$ ]]; then
  echo "devnet-slash: could not read the hoster node id" >&2
  exit 1
fi
# The log prints the short (16-hex) node id; match that prefix.
HOSTER_SHORT=${HOSTER_ID:0:16}
echo "hoster node id: $HOSTER_ID (log prefix $HOSTER_SHORT)"

# Node A: the validator. Commits to shard 0 against a root B does not have, so
# B must fail and be slashed. Dials B so it can reach it by node id.
"$BIN" \
  --role validator \
  --network "$NET" \
  --listen "/ip4/127.0.0.1/udp/$PORT_VALIDATOR/quic-v1" \
  --key-path "$KV" \
  --dial "/ip4/127.0.0.1/udp/$PORT_HOSTER/quic-v1" \
  --commitment "$HOSTER_ID:0:$WRONG_ROOT:256:4096" \
  >"$LA" 2>&1 &
pids+=($!)

# Wait for the validator to slash the hoster (it logs a warning naming the
# hoster when a PoSt fails).
slashed=0
for _ in $(seq 1 $((WAIT_SECS * 10))); do
  if grep -q "PoSt failed; the hoster is slashed" "$LA" 2>/dev/null \
     && grep -q "$HOSTER_SHORT" "$LA" 2>/dev/null; then
    slashed=1
    break
  fi
  if ! kill -0 "${pids[1]}" 2>/dev/null; then break; fi
  sleep 0.1
done

echo "=== validator log (tail) ==="
strip_ansi < "$LA" | tail -30

if [[ "$slashed" -ne 1 ]]; then
  echo "devnet-slash: the validator did not slash the hoster" >&2
  exit 1
fi
# Require an actual slash of this hoster, not just any fault line.
if ! grep -q "PoSt failed; the hoster is slashed" "$LA" 2>/dev/null \
   || ! grep -q "$HOSTER_SHORT" "$LA" 2>/dev/null; then
  echo "devnet-slash: no slash of the hoster recorded" >&2
  exit 1
fi

echo "devnet-slash: OK — the validator slashed the hoster over QUIC"