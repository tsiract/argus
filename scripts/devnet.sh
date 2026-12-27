#!/usr/bin/env bash
# Argus devnet — two real `argus-node` processes over QUIC.
#
#   scripts/devnet.sh          # two nodes; asserts a SnapshotCommit round-trips
#   make devnet                # the same, via the Makefile
#
# Node A listens; node B dials A (which runs the signed handshake and the
# network-id gate), then broadcasts a SnapshotCommit on the `argus/snapshots`
# gossip topic. The script waits for A to *receive* that exact payload and fails
# if it does not — so a green run is proof that two independent processes
# authenticated each other and exchanged a commit over the real wire. Both nodes
# are torn down on exit — success, failure, or signal.
set -euo pipefail

NETWORK="${ARGUS_NETWORK:-argus-devnet}"
PORT_A="${ARGUS_DEVNET_PORT_A:-41001}"
PORT_B="${ARGUS_DEVNET_PORT_B:-41002}"
LOG_DIR="${TMPDIR:-/tmp}"
LOG_A="$LOG_DIR/argus-devnet-a.log"
LOG_B="$LOG_DIR/argus-devnet-b.log"
# Distinct per-node identity key files: both nodes default to `./node.key`, so
# without this they would share an identity (and thus a PeerId). Removed below
# for a deterministic fresh keypair each run.
KEY_A="$LOG_DIR/argus-devnet-a.key"
KEY_B="$LOG_DIR/argus-devnet-b.key"

# The commit the two nodes must exchange. Its bytes travel as the gossip payload.
COMMIT="${ARGUS_DEVNET_COMMIT:-argus-devnet-commit}"
COMMIT_HEX=$(printf '%s' "$COMMIT" | od -An -tx1 | tr -d ' \n')

cd "$(dirname "$0")/.."

# `tracing` styles the field name and `=` with ANSI escapes even when the log is
# a file, so the assertions below match plain text after stripping them.
strip_ansi() { sed $'s/\x1b\\[[0-9;]*m//g'; }

echo "building argus-node (--features libp2p) …"
cargo build -p argus-node --features libp2p
BIN="${ARGUS_DEVNET_BIN:-target/debug/argus-node}"

: >"$LOG_A"
: >"$LOG_B"
rm -f "$KEY_A" "$KEY_B"

pids=()
cleanup() {
  for pid in "${pids[@]:-}"; do
    [[ -n "${pid:-}" ]] && kill "$pid" 2>/dev/null || true
  done
  wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

# --- node A: the listener --------------------------------------------------

"$BIN" --network "$NETWORK" --listen "/ip4/127.0.0.1/udp/$PORT_A/quic-v1" \
  --key-path "$KEY_A" \
  >"$LOG_A" 2>&1 &
pids+=("$!")

# Wait for A to report a dialable address (`… /p2p/<peerid>`).
A_ADDR=""
for _ in $(seq 1 100); do
  A_ADDR=$(strip_ansi <"$LOG_A" | grep -o 'wire listening address=[^ ]*' | head -n1 | sed 's/^wire listening address=//' || true)
  [[ -n "$A_ADDR" ]] && break
  sleep 0.1
done
if [[ -z "$A_ADDR" ]]; then
  echo "node A never reported a listen address — see $LOG_A" >&2
  exit 1
fi
A_NET=$(strip_ansi <"$LOG_A" | grep -o 'network_id=[^ ]*' | head -n1 | sed 's/^network_id=//' || true)
echo "node A listening at $A_ADDR (network $A_NET)"

# --- node B: dials A and announces the commit ------------------------------

"$BIN" --network "$NETWORK" --listen "/ip4/127.0.0.1/udp/$PORT_B/quic-v1" \
  --key-path "$KEY_B" \
  --dial "$A_ADDR" --announce "$COMMIT_HEX" \
  >"$LOG_B" 2>&1 &
pids+=("$!")

# Wait for B to have dialed (handshake) A.
for _ in $(seq 1 100); do
  strip_ansi <"$LOG_B" | grep -q 'wire dialed' && break
  sleep 0.1
done
if ! strip_ansi <"$LOG_B" | grep -q 'wire dialed'; then
  echo "node B failed to dial A — see $LOG_B" >&2
  exit 1
fi
echo "node B dialed A and announced commit ($COMMIT / $COMMIT_HEX)"

# --- assert A received the commit ------------------------------------------

received=0
for _ in $(seq 1 100); do
  if strip_ansi <"$LOG_A" | grep -q "payload=$COMMIT_HEX"; then
    received=1
    break
  fi
  sleep 0.1
done

echo
if [[ "$received" -eq 1 ]]; then
  B_NET=$(strip_ansi <"$LOG_B" | grep -o 'network_id=[^ ]*' | head -n1 | sed 's/^network_id=//' || true)
  if [[ "$A_NET" == "$B_NET" ]]; then
    echo "devnet OK — two nodes on network $A_NET exchanged the commit '$COMMIT' over QUIC"
    exit 0
  fi
  echo "devnet FAILED — network id mismatch: A=$A_NET B=$B_NET" >&2
  exit 1
fi

echo "devnet FAILED — node A never received the commit (see $LOG_A, $LOG_B)" >&2
exit 1
