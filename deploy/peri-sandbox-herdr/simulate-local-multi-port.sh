#!/usr/bin/env bash
# Local multi-port simulation WITHOUT Herdr/SSH.
# Bind via PERI_SWARM_BUN_BIND (no --bind CLI). Only flag: --disabled-srt.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$ROOT/../.." && pwd)"
BIN="${PERI_SANDBOX_BIN:-}"
WORKDIR="${TMPDIR:-/tmp}/peri-sandbox-herdr-sim-$$"
COMPOSE="$ROOT/herdr-compose.yml"
GEN="$ROOT/generate-nodes-file.py"

if [[ -z "$BIN" ]]; then
  if [[ -x "$REPO/target/debug/peri-sandbox" ]]; then
    BIN="$REPO/target/debug/peri-sandbox"
  elif [[ -x "$REPO/target/release/peri-sandbox" ]]; then
    BIN="$REPO/target/release/peri-sandbox"
  elif command -v peri-sandbox >/dev/null 2>&1; then
    BIN="$(command -v peri-sandbox)"
  else
    echo "build peri-sandbox first, or set PERI_SANDBOX_BIN" >&2
    exit 1
  fi
fi

mkdir -p "$WORKDIR"/{a,b,ctrl}
# peri-sandbox requires sandboxes roots mode 0700 (not world-readable TMPDIR defaults).
chmod 0700 "$WORKDIR/a" "$WORKDIR/b" "$WORKDIR/ctrl"
cleanup() {
  [[ -n "${PID_A:-}" ]] && kill "$PID_A" 2>/dev/null || true
  [[ -n "${PID_B:-}" ]] && kill "$PID_B" 2>/dev/null || true
  [[ -n "${PID_C:-}" ]] && kill "$PID_C" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$WORKDIR"
}
trap cleanup EXIT

export BOX_A_TOKEN=sim-a
export BOX_B_TOKEN=sim-b

echo "binary: $BIN"

# Workers on compose-forwarded controller ports
PERI_SANDBOX_NODE_ID=box-a \
PERI_SWARM_BUN_TOKEN="$BOX_A_TOKEN" \
PERI_SWARM_SANDBOXES_ROOT="$WORKDIR/a" \
PERI_SWARM_BUN_BIND=127.0.0.1:18081 \
  "$BIN" serve --disabled-srt &
PID_A=$!

PERI_SANDBOX_NODE_ID=box-b \
PERI_SWARM_BUN_TOKEN="$BOX_B_TOKEN" \
PERI_SWARM_SANDBOXES_ROOT="$WORKDIR/b" \
PERI_SWARM_BUN_BIND=127.0.0.1:18082 \
  "$BIN" serve --disabled-srt &
PID_B=$!

for i in 1 2 3 4 5 6 7 8 9 10; do
  curl -fsS "http://127.0.0.1:18081/healthz" >/dev/null 2>&1 && \
  curl -fsS "http://127.0.0.1:18082/healthz" >/dev/null 2>&1 && break
  sleep 0.5
done
curl -fsS "http://127.0.0.1:18081/healthz" >/dev/null
curl -fsS "http://127.0.0.1:18082/healthz" >/dev/null

python3 "$GEN" "$COMPOSE" >"$WORKDIR/nodes.yml"
echo "NODES_FILE:"
cat "$WORKDIR/nodes.yml"

PERI_SWARM_BUN_TOKEN=sim-ctrl \
PERI_SANDBOX_NODES_FILE="$WORKDIR/nodes.yml" \
PERI_SWARM_SANDBOXES_ROOT="$WORKDIR/ctrl" \
PERI_SWARM_BUN_BIND=127.0.0.1:8081 \
  "$BIN" serve --disabled-srt &
PID_C=$!

for i in 1 2 3 4 5 6 7 8 9 10; do
  curl -fsS "http://127.0.0.1:8081/healthz" >/dev/null 2>&1 && break
  sleep 0.5
done

export PERI_SWARM_SANDBOX_BASE_URL=http://127.0.0.1:8081
curl -fsS "$PERI_SWARM_SANDBOX_BASE_URL/healthz"
echo
echo "OK: swarm exit $PERI_SWARM_SANDBOX_BASE_URL healthy (workers 18081/18082 behind NODES_FILE)"

if ! command -v herdr-compose >/dev/null 2>&1; then
  echo "gap: herdr-compose not on PATH (KonghaYao/herdr-compose); skipped real up/ps/down"
fi
if ! command -v hc >/dev/null 2>&1; then
  echo "gap: Herdr Core hc not on PATH; real multi-machine up not exercised"
fi
