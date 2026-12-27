#!/usr/bin/env bash
# Argus local devnet — spin N nodes sharing one genesis, then query across them.
#
#   scripts/devnet.sh [N]     # N nodes (default 3), ports 8081..8081+N-1
#   make devnet               # the same, via the Makefile
#
# Every node is an `argus-api` server launched with the same `--network`, so all
# of them derive the *same* NetworkId — "shared genesis" made literal, and
# visible on each node's /health and /metrics. The script waits for every node to
# report healthy, indexes one small corpus into each (standing in for the
# peer-to-peer index gossip that lands with the transport), then runs one
# scripted query across the whole devnet and asserts that every node agrees on
# both the network identity and the top hit. Nodes are torn down on exit —
# success, failure, or signal.
set -euo pipefail

N="${1:-3}"
NETWORK="${ARGUS_NETWORK:-argus-devnet}"
BASE_PORT="${ARGUS_DEVNET_PORT:-8081}"
BIN="${ARGUS_DEVNET_BIN:-target/debug/argus-api}"
LOG_DIR="${TMPDIR:-/tmp}"

cd "$(dirname "$0")/.."

if [[ ! -x "$BIN" ]]; then
  echo "building argus-api …"
  cargo build -p argus-api
fi

pids=()
cleanup() {
  for pid in "${pids[@]:-}"; do
    [[ -n "${pid:-}" ]] && kill "$pid" 2>/dev/null || true
  done
  wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

# Extract a string / number field from a flat JSON document (no jq dependency).
json_str() {
  printf '%s' "$1" | grep -o "\"$2\":\"[^\"]*\"" | head -n1 | sed 's/^.*:"//; s/"$//' || true
}
json_num() {
  printf '%s' "$1" | grep -o "\"$2\":[0-9]*" | head -n1 | sed 's/^.*://' || true
}

# --- launch ----------------------------------------------------------------

ports=()
for ((i = 0; i < N; i++)); do
  port=$((BASE_PORT + i))
  ports+=("$port")
  "$BIN" --bind "127.0.0.1:$port" --network "$NETWORK" \
    >"$LOG_DIR/argus-devnet-$port.log" 2>&1 &
  pids+=("$!")
done

echo "devnet: $N node(s) on ports ${ports[*]} · network '$NETWORK'"

# --- wait for health -------------------------------------------------------

for port in "${ports[@]}"; do
  up=0
  for _ in $(seq 1 50); do
    if curl -sf "http://127.0.0.1:$port/health" >/dev/null 2>&1; then
      up=1
      break
    fi
    sleep 0.2
  done
  if [[ "$up" -ne 1 ]]; then
    echo "node on port $port failed to start — see $LOG_DIR/argus-devnet-$port.log" >&2
    exit 1
  fi
done

# --- seed one corpus into every node --------------------------------------
# Single-quoted attributes keep the HTML free of double quotes, so it embeds in
# the JSON request body without escaping. (The parser reads both quote styles.)

seed_page() {
  local port="$1" url="$2" html="$3"
  curl -sf -X POST "http://127.0.0.1:$port/index" \
    -H 'Content-Type: application/json' \
    --data-binary "{\"url\":\"$url\",\"html\":\"$html\"}" >/dev/null
}

PAGE_RUST="<html lang='en'><head><title>Rust for search</title><meta name='description' content='Why Rust fits a decentralized search engine.'><link rel='canonical' href='https://argus.example/rust'></head><body><h1>Rust for search</h1><p>rust rust memory safety concurrency search engine index</p></body></html>"
PAGE_GO="<html lang='en'><head><title>Go for search</title><meta name='description' content='Go for networked services.'></head><body><h1>Go for search</h1><p>go goroutines channels search service backend</p></body></html>"

for port in "${ports[@]}"; do
  seed_page "$port" "https://argus.example/rust" "$PAGE_RUST"
  seed_page "$port" "https://argus.example/go" "$PAGE_GO"
done

# --- one scripted query across the devnet ---------------------------------

QUERY="${ARGUS_DEVNET_QUERY:-rust}"
echo "querying '$QUERY' across all nodes …"
printf '  %-8s %-7s %-22s %-5s %s\n' "node" "port" "network_id" "hits" "top hit"

expected_net=""
expected_top=""
fail=0
idx=0
for port in "${ports[@]}"; do
  idx=$((idx + 1))
  health=$(curl -sf "http://127.0.0.1:$port/health")
  result=$(curl -sf "http://127.0.0.1:$port/search?q=$QUERY&limit=3")

  net_id=$(json_str "$health" network_id)
  hits=$(json_num "$result" count)
  top=$(json_str "$result" url) # first hit's url

  printf '  %-8s %-7s %-22s %-5s %s\n' "node-$idx" "$port" "$net_id" "${hits:-0}" "${top:-<none>}"

  if [[ -z "$expected_net" ]]; then
    expected_net="$net_id"
    expected_top="$top"
  else
    [[ "$net_id" == "$expected_net" ]] || { echo "FAIL: node-$idx network_id $net_id ≠ $expected_net" >&2; fail=1; }
    [[ "$top" == "$expected_top" ]] || { echo "FAIL: node-$idx top hit $top ≠ $expected_top" >&2; fail=1; }
  fi
  [[ -n "$top" ]] || { echo "FAIL: node-$idx returned no hits for '$QUERY'" >&2; fail=1; }
done

echo
if [[ "$fail" -eq 0 ]]; then
  echo "devnet OK — $N node(s) share genesis $expected_net and agree on the top hit $expected_top"
else
  echo "devnet FAILED" >&2
  exit 1
fi
