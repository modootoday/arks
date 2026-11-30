#!/usr/bin/env bash
# Launch cgroup-isolated Docker Kinetic v2.0 reliability, stability, and performance benchmark (K1-K6).
#
# Usage:
#   bash verify/bench/run-kinetic-bench-docker.sh [--cpus 2] [--memory 768m] \
#     [--arks-bin target/release/arks]
#
# Outputs (gitignored):
#   verify/out/kinetic-bench/{receipt.json, report.md}

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

CPUS="2"
MEMORY="768m"
NOFILE="2048:2048"
ARKS_BIN="target/release/arks"
IMAGE_TAG="arks-stress:latest"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --cpus) CPUS="$2"; shift 2 ;;
    --memory) MEMORY="$2"; shift 2 ;;
    --nofile) NOFILE="$2"; shift 2 ;;
    --arks-bin) ARKS_BIN="$2"; shift 2 ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

OUT_DIR="$ROOT/verify/out/kinetic-bench"
mkdir -p "$OUT_DIR"

if ! docker image inspect "$IMAGE_TAG" >/dev/null 2>&1; then
  echo "Building $IMAGE_TAG image..."
  docker build -t "$IMAGE_TAG" -f verify/stress/Dockerfile verify/stress
fi

ABS_BIN="$(cd "$(dirname "$ARKS_BIN")" && pwd)/$(basename "$ARKS_BIN")"
if [[ ! -f "$ABS_BIN" ]]; then
  echo "ERROR: arks binary not found at $ABS_BIN (run cargo build -p arks --release)" >&2
  exit 1
fi

echo "Running Docker Kinetic v2.0 benchmark (cpus=$CPUS, mem=$MEMORY, bin=$ABS_BIN)..."
docker run --rm \
  --entrypoint python3 \
  --cpus="$CPUS" \
  --memory="$MEMORY" \
  --memory-swap="$MEMORY" \
  --ulimit "nofile=$NOFILE" \
  -e ARKS_IN_DOCKER=1 \
  -v "$OUT_DIR:/out" \
  -v "$ROOT/verify/bench/kinetic_bench.py:/bench/kinetic_bench.py:ro" \
  -v "$ABS_BIN:/usr/local/bin/arks:ro" \
  "$IMAGE_TAG" \
  /bench/kinetic_bench.py \
  --arks-bin /usr/local/bin/arks \
  --git-bin /usr/bin/git \
  --out-dir /out

echo "Artifacts written to: $OUT_DIR/{receipt.json, report.md}"
