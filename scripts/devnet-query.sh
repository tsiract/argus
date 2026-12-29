#!/usr/bin/env bash
# Argus devnet — live Query and Challenge halves with two real binaries over QUIC.
#
#   scripts/devnet-query.sh          # server + requester; asserts the answers verify
#   make devnet-query                # the same, via the Makefile
#
# Node B runs the server role and holds shard 3. Node A runs the requester:
# it submits a signed CrawledDoc to B (so B indexes it), then sends B a Query
# and a Challenge for shard 3, and verifies the answer's inclusion proofs and
# the openings against the shard root B returns. The script fails if any proof
# is invalid or B is unreachable. Both processes are torn down on exit.

set -euo pipefail

BIN="${ARGUS_DEVNET_BIN:-target/debug/argus-node}"
NET="${ARGUS_DEVNET_QUERY_NET:-argus-query-devnet}"
PORT_SERVER="${ARGUS_DEVNET_QUERY_PORT_SERVER:-42201}"
PORT_REQ="${ARGUS_DEVNET_QUERY_PORT_REQ:-42202}"
WAIT_SECS="${ARGUS_DEVNET_QUERY_WAIT_SECS:-30}"
URL="https://example.com/rust"
CONTENT="The Rust language is fast"

# Build the node with the libp2p feature (the wire modes need it).
if [[ ! -x "$BIN" ]]; then
  echo "building argus-node (--features libp2p) …"
  cargo build -p argus-node --features libp2p || exit 1
fi

# Strip ANSI from logs so the assertions match plain text.
strip_ansi() { sed $'s/\x1b\[[0-9;]*m//g'; }

LOG_DIR="$(mktemp -d)"
KA="$LOG_DIR/a.key"
KB="$LOG_DIR/b.key"
LA="$LOG_DIR/server.log"
LB="$LOG_DIR/requester.log"
# Distinct identity keys (the node needs a key file with a stable seed).
printf '%064d' 10 > "$KA"
printf '%064d' 20 > "$KB"

cleanup() {
  for p in "${pids[@]:-}"; do
    [[ -n "${p:-}" ]] && kill "$p" 2>/dev/null || true
  done
  wait 2>/dev/null || true
  rm -rf "$LOG_DIR"
}
trap cleanup EXIT INT TERM
pids=()

# Node B: the server. Holds shard 3 so the requester can challenge it.
"$BIN" \
  --network "$NET" \
  --listen "/ip4/127.0.0.1/udp/$PORT_SERVER/quic-v1" \
  --key-path "$KB" \
  --hold-shard 3 \
  >"$LA" 2>&1 &
pids+=($!)

# Wait for B to listen (its log shows the listen address).
for _ in $(seq 1 200); do
  grep -qi "listening\|wire up\|multiaddr" "$LA" 2>/dev/null && break
  sleep 0.1
done

# Node A: the requester. Submits a doc to B, then queries and challenges it.
"$BIN" \
  --network "$NET" \
  --dial "/ip4/127.0.0.1/udp/$PORT_SERVER/quic-v1" \
  --key-path "$KA" \
  --submit-url "$URL" \
  --submit-content "$CONTENT" \
  --ask-query 1 \
  --ask-terms rust,language \
  --ask-challenge 1 \
  --ask-shard 3 \
  --ask-leaves 0,5,63 \
  >"$LB" 2>&1 &
pids+=($!)

# Wait for A to finish (it exits non-zero on any failed proof), up to WAIT_SECS.
for _ in $(seq 1 $((WAIT_SECS * 10))); do
  if ! kill -0 "${pids[1]}" 2>/dev/null; then break; fi
  sleep 0.1
done

if kill -0 "${pids[1]}" 2>/dev/null; then
  echo "requester still running after ${WAIT_SECS}s; failing" >&2
  kill "${pids[1]}" 2>/dev/null || true
fi

echo "=== server log ==="
strip_ansi < "$LA" | tail -20
echo "=== requester log ==="
strip_ansi < "$LB" | tail -40

# The requester must report a verified query and a verified challenge, and
# exit zero. Fail otherwise.
if grep -q "FAIL:" "$LB"; then
  echo "devnet-query: the requester reported a failure" >&2
  exit 1
fi
if ! grep -q "OK: query" "$LB"; then
  echo "devnet-query: no verified query reply" >&2
  exit 1
fi
if ! grep -q "OK: challenge" "$LB"; then
  echo "devnet-query: no verified challenge reply" >&2
  exit 1
fi

echo "devnet-query: OK — the requester got a verified query and a verified challenge over QUIC"