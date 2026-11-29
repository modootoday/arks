#!/usr/bin/env bash
# Launch cgroup-isolated Docker 24-workload scale performance benchmark (arks vs stock git).
#
# Usage:
#   bash verify/bench/run-scale-docker.sh [--cpus 2] [--memory 768m] \
#     [--arks-bin target/release/arks] [--repeats 3] [--assert-targets]
#
# Outputs (gitignored):
#   verify/out/scale-bench/{receipt.json, report.md}

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

CPUS="2"
MEMORY="768m"
NOFILE="2048:2048"
ARKS_BIN="target/release/arks"
REPEATS="3"
ASSERT_TARGETS=""
IMAGE_TAG="arks-stress:latest"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --cpus) CPUS="$2"; shift 2 ;;
    --memory) MEMORY="$2"; shift 2 ;;
    --nofile) NOFILE="$2"; shift 2 ;;
    --arks-bin) ARKS_BIN="$2"; shift 2 ;;
    --repeats) REPEATS="$2"; shift 2 ;;
    --assert-targets) ASSERT_TARGETS="--assert-targets"; shift ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

OUT_DIR="$ROOT/verify/out/scale-bench"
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

EXTRA_ARGS=()
if [[ -n "$ASSERT_TARGETS" ]]; then
  EXTRA_ARGS+=("$ASSERT_TARGETS")
fi

echo "Running Docker scale benchmark (cpus=$CPUS, mem=$MEMORY, bin=$ABS_BIN, repeats=$REPEATS)..."
docker run --rm \
  --entrypoint python3 \
  --cpus="$CPUS" \
  --memory="$MEMORY" \
  --memory-swap="$MEMORY" \
  --ulimit "nofile=$NOFILE" \
  -e ARKS_IN_DOCKER=1 \
  -v "$OUT_DIR:/out" \
  -v "$ROOT/verify/bench/scale_bench.py:/bench/scale_bench.py:ro" \
  -v "$ABS_BIN:/usr/local/bin/arks:ro" \
  "$IMAGE_TAG" \
  /bench/scale_bench.py \
  --arks-bin /usr/local/bin/arks \
  --git-bin /usr/bin/git \
  --repeats "$REPEATS" \
  --out-dir /out \
  "${EXTRA_ARGS[@]}"

echo "Artifacts written to: $OUT_DIR/{receipt.json, report.md}"
