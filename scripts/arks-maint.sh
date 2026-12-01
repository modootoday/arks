#!/usr/bin/env bash
# Operational dogfooding wrapper for maintaining the v1.0 line with arks itself.
#
# Usage:
#   bash scripts/arks-maint.sh sweep [extra agy-governance-check sweep flags...]
#   bash scripts/arks-maint.sh gate [--base origin/v1.0] [extra gate flags...]
#   bash scripts/arks-maint.sh dogfood [--pack core|pack-a|pack-b|pack-c|pack-d|pack-e|all] [--out-dir <dir>] [flags...]
#   bash scripts/arks-maint.sh exec <git-subcommand-and-args...>
#   bash scripts/arks-maint.sh hub <gh-subcommand-and-args...>
#   bash scripts/arks-maint.sh fsck
#   bash scripts/arks-maint.sh release-check --tag v1.3.x [extra release-cadence-check flags...]
#
# Environment overrides:
#   ARKS_BIN           Path to compiled arks binary (default: ./target/release/arks)
#   ARKS_DOGFOOD_LOG   JSONL telemetry log path (default: .spec.local/dogfood/routine.jsonl)
#   ARKS_DOGFOOD_WAVE  Telemetry wave tag (default: routine)
#
# Normative SoT: .spec/sot/v1-dogfooding-maintenance-routine.sot.md
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARKS_BIN="${ARKS_BIN:-${REPO_ROOT}/target/release/arks}"
ARKS_DOGFOOD_LOG="${ARKS_DOGFOOD_LOG:-${REPO_ROOT}/.spec.local/dogfood/routine.jsonl}"
ARKS_DOGFOOD_WAVE="${ARKS_DOGFOOD_WAVE:-routine}"

ensure_arks() {
  if [[ ! -x "${ARKS_BIN}" ]]; then
    echo "[arks-maint] building release arks binary at ${ARKS_BIN} ..." >&2
    (cd "${REPO_ROOT}" && cargo build --release -p arks)
  fi
}

log_exec() {
  local personality="$1"
  local rc="$2"
  local dur_ms="$3"
  shift 3
  mkdir -p "$(dirname "${ARKS_DOGFOOD_LOG}")"
  python3 -I - "$ARKS_DOGFOOD_LOG" "$ARKS_DOGFOOD_WAVE" "$personality" "$rc" "$dur_ms" "$@" <<'PY'
import datetime, json, pathlib, sys
log_path, wave, personality, rc, dur_ms = sys.argv[1:6]
argv = sys.argv[6:]
entry = {
    "ts": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "wave": wave,
    "suite": "routine-exec",
    "level": "D2" if personality == "git" else "D3",
    "personality": personality,
    "argv": argv,
    "exit_code": int(rc),
    "duration_ms": float(dur_ms),
    "max_rss_kb": None,
    "oracle_exit_code": None,
    "oracle_match": None,
    "fallback_used": False,
    "friction_id": None,
    "severity": None,
    "stderr_excerpt": "",
}
with pathlib.Path(log_path).open("a", encoding="utf-8") as fh:
    fh.write(json.dumps(entry) + "\n")
PY
}

cmd="${1:-help}"
if [[ $# -gt 0 ]]; then
  shift
fi

case "${cmd}" in
  sweep)
    ensure_arks
    exec python3 -I "${REPO_ROOT}/verify/scripts/agy-governance-check.py" sweep \
      --vcs-bin "${ARKS_BIN}" \
      --forge-bin "${ARKS_BIN}" \
      --dogfood-log "${ARKS_DOGFOOD_LOG}" \
      --dogfood-wave "${ARKS_DOGFOOD_WAVE}" \
      "$@"
    ;;
  gate)
    ensure_arks
    exec python3 -I "${REPO_ROOT}/verify/scripts/agy-governance-check.py" gate \
      --vcs-bin "${ARKS_BIN}" \
      --forge-bin "${ARKS_BIN}" \
      --dogfood-log "${ARKS_DOGFOOD_LOG}" \
      --dogfood-wave "${ARKS_DOGFOOD_WAVE}" \
      "$@"
    ;;
  dogfood)
    ensure_arks
    exec python3 -I "${REPO_ROOT}/verify/scripts/run-v1-dogfood-routine.py" \
      --arks-bin "${ARKS_BIN}" \
      --repo "${REPO_ROOT}" \
      "$@"
    ;;
  exec)
    ensure_arks
    t0="$(python3 -I -c 'import time; print(time.perf_counter())')"
    set +e
    ARKS_PERSONALITY=git "${ARKS_BIN}" "$@"
    rc=$?
    set -e
    dur_ms="$(python3 -I -c "import time; print(round((time.perf_counter() - ${t0}) * 1000.0, 2))")"
    log_exec "git" "${rc}" "${dur_ms}" "$@"
    exit "${rc}"
    ;;
  hub)
    ensure_arks
    t0="$(python3 -I -c 'import time; print(time.perf_counter())')"
    set +e
    ARKS_PERSONALITY=gh "${ARKS_BIN}" "$@"
    rc=$?
    set -e
    dur_ms="$(python3 -I -c "import time; print(round((time.perf_counter() - ${t0}) * 1000.0, 2))")"
    log_exec "gh" "${rc}" "${dur_ms}" "$@"
    exit "${rc}"
    ;;
  fsck)
    # External stock-git integrity oracle after mutating dogfood operations.
    exec git fsck --full --strict
    ;;
  release-check)
    exec python3 -I "${REPO_ROOT}/scripts/release-cadence-check.py" "$@"
    ;;
  help|-h|--help)
    sed -n '2,18p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    ;;
  *)
    echo "[arks-maint] unknown subcommand: ${cmd} (try: sweep|gate|dogfood|exec|hub|fsck|release-check|help)" >&2
    exit 2
    ;;
esac
