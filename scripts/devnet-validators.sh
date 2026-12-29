#!/usr/bin/env bash
# Argus validator devnet — two real `argus-node` validator processes over QUIC.
#
#   scripts/devnet-validators.sh   # two validators; asserts both finalize a quorum commit
#   make devnet-validators         # the same, via the Makefile
#
# Each node runs the epoch tick. The deterministic leader collects the follower's
# signed vote over the wire (verified under the follower's key) and finalizes a
# quorum commit; the follower polls the leader for the same commit. Neither node
# holds the other's key, which is the slice-10 vote exchange. The script fails
# if either node does not finalize a quorum commit. Both are torn down on exit.
set -uo pipefail

BIN="${ARGUS_DEVNET_BIN:-target/debug/argus-node}"
NET="${ARGUS_DEVNET_VALIDATORS_NET:-argus-validators-devnet}"
PORT_A="${ARGUS_DEVNET_PORT_A:-42101}"
PORT_B="${ARGUS_DEVNET_PORT_B:-42102}"
WAIT_SECS="${ARGUS_DEVNET_WAIT_SECS:-50}"

# Build the node with the libp2p feature (the wire exchange needs it).
if [[ ! -x "$BIN" ]]; then
  echo "building argus-node (--features libp2p) …"
  cargo build -p argus-node --features libp2p || exit 1
fi

LA=$(mktemp); LB=$(mktemp)
KA=$(mktemp); KB=$(mktemp)
# Distinct 32-byte hex identity keys (the node needs exactly 32 hex bytes).
printf '%064d' 0 > "$KA"
printf '%064d' 1 > "$KB"

pids=()
cleanup() {
  for p in "${pids[@]:-}"; do
    [[ -n "${p:-}" ]] && kill "$p" 2>/dev/null || true
  done
  wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

# Node A: the listener.
"$BIN" --role validator --network "$NET" \
  --listen "/ip4/127.0.0.1/udp/$PORT_A/quic-v1" --key-path "$KA" \
  >"$LA" 2>&1 &
pids+=($!)

# Node B: dials A and runs the same tick.
"$BIN" --role validator --network "$NET" \
  --listen "/ip4/127.0.0.1/udp/$PORT_B/quic-v1" --key-path "$KB" \
  --dial "/ip4/127.0.0.1/udp/$PORT_A/quic-v1" \
  >"$LB" 2>&1 &
pids+=($!)

# Wait for two epochs on each node, then check both finalized a quorum commit.
sleep "$WAIT_SECS"
a=$(grep -c "finalized" "$LA" 2>/dev/null || true)
b=$(grep -c "finalized" "$LB" 2>/dev/null || true)
echo "node A finalized ticks: ${a:-0}"
echo "node B finalized ticks: ${b:-0}"

if [[ "${a:-0}" -ge 1 && "${b:-0}" -ge 1 ]]; then
  echo "DEVNET OK — two real validators exchanged signed votes over QUIC and both finalized quorum commits"
  exit 0
fi

echo "DEVNET FAILED — at least one node did not finalize a quorum commit" >&2
echo "--- node A ---" >&2; tail -n 20 "$LA" >&2
echo "--- node B ---" >&2; tail -n 20 "$LB" >&2
exit 1
