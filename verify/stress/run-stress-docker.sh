#!/usr/bin/env bash
# Launch cgroup-isolated Docker overload stress & chaos benchmark for arks.
#
# Usage:
#   bash verify/stress/run-stress-docker.sh [--profile quick|overload|endurance] \
#     [--scenarios s1,s2,s3,s4,s5,s6] [--soak-minutes 5] [--cpus 1.5] [--memory 768m] \
#     [--arks-bin /path/to/arks] [--arks-image ghcr.io/modootoday/arks:1.2.0]
#
# Outputs (gitignored):
#   verify/out/stress-<profile>/{receipt.json, telemetry.csv, report.md}
#
# Cite: .spec/sot/stress-overload-verification.sot.md
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

PROFILE="overload"
SCENARIOS="s1,s2,s3,s4,s5,s6"
SOAK_MINUTES=""
CPUS="1.5"
MEMORY="768m"
NOFILE="1024:1024"
ARKS_IMAGE="ghcr.io/modootoday/arks:1.2.0"
ARKS_BIN_OVERRIDE=""
IMAGE_TAG="arks-stress:local"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --profile) PROFILE="$2"; shift 2 ;;
    --scenarios) SCENARIOS="$2"; shift 2 ;;
    --soak-minutes) SOAK_MINUTES="$2"; shift 2 ;;
    --cpus) CPUS="$2"; shift 2 ;;
    --memory) MEMORY="$2"; shift 2 ;;
    --nofile) NOFILE="$2"; shift 2 ;;
    --arks-image) ARKS_IMAGE="$2"; shift 2 ;;
    --arks-bin) ARKS_BIN_OVERRIDE="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

OUT_DIR="$ROOT/verify/out/stress-${PROFILE}"
mkdir -p "$OUT_DIR"

echo "Building cgroup-isolated stress image ($IMAGE_TAG from $ARKS_IMAGE)..."
docker build \
  --build-arg "ARKS_IMAGE=$ARKS_IMAGE" \
  -f "$ROOT/verify/stress/Dockerfile" \
  -t "$IMAGE_TAG" \
  "$ROOT/verify/stress" >/dev/null

EXTRA_MOUNTS=()
if [[ -n "$ARKS_BIN_OVERRIDE" ]]; then
  ABS_BIN="$(realpath "$ARKS_BIN_OVERRIDE")"
  EXTRA_MOUNTS+=(-v "$ABS_BIN:/usr/local/bin/arks:ro")
fi

EXTRA_ARGS=()
if [[ -n "$SOAK_MINUTES" ]]; then
  EXTRA_ARGS+=(--soak-minutes "$SOAK_MINUTES")
fi

echo "Running Docker stress suite (profile=$PROFILE, scenarios=$SCENARIOS, cpus=$CPUS, mem=$MEMORY, nofile=$NOFILE)..."
set +e
docker run --rm \
  --cpus="$CPUS" \
  --memory="$MEMORY" \
  --memory-swap="$MEMORY" \
  --ulimit "nofile=$NOFILE" \
  --mount type=tmpfs,destination=/tmp/enospc,tmpfs-size=16m \
  -v "$OUT_DIR:/out" \
  "${EXTRA_MOUNTS[@]}" \
  "$IMAGE_TAG" \
  --profile "$PROFILE" \
  --scenarios "$SCENARIOS" \
  "${EXTRA_ARGS[@]}" \
  --out-dir /out \
  --enospc-dir /tmp/enospc
RC=$?
set -e

echo "Artifacts written to: $OUT_DIR/{receipt.json, telemetry.csv, report.md}"
exit "$RC"
