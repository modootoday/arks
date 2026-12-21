#!/usr/bin/env bash
# Reflink probe and per-device-pair fallback Docker clean-room runner
# (issues #1149 and #1150; ADR 20261221071212 Decision 10 step (a)).
#
# Stages:
#   1/8  arks-vfs tests, every target (reflink_probe, reflink_fallback_record,
#        clone_precheck_equivalence, g59, g64, lib unit tests, ...)
#   2/8  arks CLI test g64_ws_mount_and_fsmonitor_cli (`arks ws vfs-probe`)
#   3/8  arks binary unit tests for clone_cow_helper and the vfs-probe text
#   4/8  arks integration suites that materialize files through clone_cow_helper
#   5/8  live smoke: `arks ws vfs-probe` (JSON and text) in a fresh repository,
#        with the filesystem type of each probed directory, plus `--path /dev/shm`
#   6/8  when the run is uid 0: the permission-dependent targets again as uid 65534
#        (setpriv), so the unwritable-directory checks run instead of skipping;
#        each must print its `ran:` marker there. Without setpriv this is a
#        recorded gap, not a failure.
#   7/8  G40 clean-room IP / license / subprocess audit
#   8/8  receipt.json + index.evidence.md
#
# Test binaries run with `--nocapture --test-threads=1` so that a test that skips
# itself prints its reason directly under its own `test <name> ...` line; the
# receipt lists every such skip. A cargo stage that ran no test, a required test
# target that did not run, or a listed suite that is missing fails the receipt.
# Totals count each test once; the non-root re-runs are counted separately.
# Designed to run inside the clean-room image `arks-verify-m1:0.1.0`. A host run is
# recorded with `in_docker: false` and is advisory only.
# Overrides: CARGO_HOME, CARGO_TARGET_DIR, ARKS_RP_EVIDENCE_DIR.
# Pass the image id from the host (`-e ARKS_RP_IMAGE_ID=$(docker inspect ... --format '{{.Id}}')`)
# so the receipt can compare it with `verify/images.lock.json`, and say where the image
# came from (`-e ARKS_RP_IMAGE_SOURCE="local build: docker compose -f verify/docker-compose.yml build toolchain"`).
set -uo pipefail

export PATH="/usr/local/cargo/bin:/opt/cargo/bin:${HOME:-/root}/.cargo/bin:$PATH"
if [ -n "${CARGO_HOME:-}" ]; then
  export PATH="${CARGO_HOME}/bin:$PATH"
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT" || exit 2

# Both are checked before anything is written: a `:?` that fires later would end the
# script before the receipt exists.
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
: "${TARGET_DIR:?}"
TIMESTAMP_UTC="$(date -u +%Y%m%d%H%M%S)"
EVIDENCE_DIR="${ARKS_RP_EVIDENCE_DIR:-.spec/evidence/${TIMESTAMP_UTC}-v225-reflink-probe-and-fallback}"
: "${EVIDENCE_DIR:?}"
mkdir -p "$EVIDENCE_DIR"

IN_DOCKER="false"
IN_DOCKER_SOURCE="none"
if [ -f "/.dockerenv" ]; then
  IN_DOCKER="true"
  IN_DOCKER_SOURCE="/.dockerenv"
elif [ "${ARKS_IN_DOCKER:-0}" = "1" ]; then
  IN_DOCKER="true"
  IN_DOCKER_SOURCE="env"
fi

fs_type() { df -T "$1" 2>/dev/null | awk 'NR==2 {print $2}'; }

GIT_VER="$(git --version 2>/dev/null || echo unavailable)"
RUST_VER="$(rustc --version 2>/dev/null || echo unavailable)"
HEAD_SHA="$(git -c safe.directory="$REPO_ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo unknown)"
# Untracked files count too (gitignored paths such as target/ stay excluded).
DIRTY="$(git -c safe.directory="$REPO_ROOT" status --porcelain --untracked-files=normal -- crates Cargo.toml Cargo.lock verify/scripts 2>/dev/null | wc -l | tr -d ' ')"
WS_VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
START_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
TMP_DIR="${TMPDIR:-/tmp}"
TMP_FS="$(fs_type "$TMP_DIR")"
TARGET_PREEXISTING="false"
if [ -n "$(ls -A "$TARGET_DIR" 2>/dev/null)" ]; then
  TARGET_PREEXISTING="true"
fi
mkdir -p "$TARGET_DIR"
TARGET_FS="$(fs_type "$TARGET_DIR")"
WORKSPACE_FS="$(fs_type "$REPO_ROOT")"
SHM_FS="$(fs_type /dev/shm)"
RUN_UID="$(id -u)"

SUMMARY="$EVIDENCE_DIR/summary.log"
{
  echo "=== Reflink Probe And Fallback Clean-Room Environment ==="
  echo "in_docker=$IN_DOCKER (source: $IN_DOCKER_SOURCE)"
  echo "git=$GIT_VER"
  echo "rustc=$RUST_VER"
  echo "head=$HEAD_SHA"
  echo "dirty_source_paths=$DIRTY"
  echo "workspace_version=$WS_VERSION"
  echo "uid=$RUN_UID"
  echo "tmp_filesystem=${TMP_FS:-unknown}"
  echo "target_filesystem=${TARGET_FS:-unknown}"
  echo "target_preexisting=$TARGET_PREEXISTING"
  echo "workspace_filesystem=${WORKSPACE_FS:-unknown}"
  echo "dev_shm_filesystem=${SHM_FS:-absent}"
  echo "cargo_build_jobs=${CARGO_BUILD_JOBS:-unset}"
} | tee "$SUMMARY"

declare -A RC

stage() {
  local key="$1" title="$2" log="$3"
  shift 3
  echo "=== $title ===" | tee -a "$SUMMARY"
  "$@" >"$EVIDENCE_DIR/$log" 2>&1
  RC[$key]=$?
  echo "$key exit=${RC[$key]}" | tee -a "$SUMMARY"
  tail -n 4 "$EVIDENCE_DIR/$log"
}

# Integration suites that materialize workspaces through clone_cow_helper. Every one
# is required: a missing suite fails the receipt instead of being dropped.
CLI_SUITES=(
  g44_ws_cli
  ws_spawn_nonempty_dir
  ws_spawn_sparse_981
  submodule_kinetic_fidelity
  sandbox_os_confinement
  share_cache_workspace_links
)
CLI_ARGS=()
CLI_PRESENT=()
CLI_MISSING=()
for s in "${CLI_SUITES[@]}"; do
  if [ -f "crates/arks/tests/$s.rs" ]; then
    CLI_ARGS+=(--test "$s")
    CLI_PRESENT+=("$s")
  else
    CLI_MISSING+=("$s")
  fi
done

ONE_BY_ONE=(-- --nocapture --test-threads=1)

live_smoke() {
  set -e
  set -x
  local bin="$TARGET_DIR/debug/arks"
  test -x "$bin"
  local work
  work="$(mktemp -d "$TMP_DIR/reflink-probe-smoke-XXXXXX")"
  : "${work:?}"
  # Everything the receipt needs is printed into live-smoke.log; drop the directory.
  # Expanded now: the trap runs after this function's locals are gone.
  # shellcheck disable=SC2064
  trap "rm -rf -- $(printf '%q' "$work")" EXIT
  export GIT_AUTHOR_NAME="Smoke" GIT_AUTHOR_EMAIL="smoke@example.com"
  export GIT_COMMITTER_NAME="Smoke" GIT_COMMITTER_EMAIL="smoke@example.com"
  export ARKS_ACTOR="smoke"
  a() { ARKS_PERSONALITY=arks "$bin" "$@"; }

  mkdir -p "$work/repo"
  cd "$work/repo"
  echo smoke >README
  a init -b main
  a add README
  a commit -m init

  # Default probe: the worktree into the default `ws spawn --cow` parent. Both lie under
  # the temp directory, so this is a same-filesystem probe of its type (recorded below).
  a ws vfs-probe --json >"$work/probe.json" 2>"$work/probe.json.err"
  cat "$work/probe.json"
  cat "$work/probe.json.err"
  local json_bool
  json_bool="$(python3 -I -c 'import json,sys; c=json.load(open(sys.argv[1])); v=c["cow_reflink_supported"]; assert isinstance(v, bool), c; print(str(v).lower())' "$work/probe.json")"
  echo "cow_reflink_supported=$json_bool"

  a ws vfs-probe >"$work/probe.txt" 2>"$work/probe.txt.err"
  cat "$work/probe.txt"
  cat "$work/probe.txt.err"
  local line src dst text_bool
  line="$(grep '^CoW reflink supported:' "$work/probe.txt")"
  text_bool="$(printf '%s\n' "$line" | sed -n 's/^CoW reflink supported: \(true\|false\) .*/\1/p')"
  if [ "$text_bool" != "$json_bool" ]; then
    echo "JSON ($json_bool) and text ($text_bool) disagree on cow_reflink_supported"
    return 1
  fi
  echo "JSON_TEXT_AGREE=$json_bool"
  src="$(printf '%s\n' "$line" | sed -n 's/.*probed \(.*\) -> \(.*\))$/\1/p')"
  dst="$(printf '%s\n' "$line" | sed -n 's/.*probed \(.*\) -> \(.*\))$/\2/p')"
  test -n "$src" && test -n "$dst"
  echo "PROBE_SRC_FS=$(fs_type "$src") PROBE_DST_FS=$(fs_type "$dst")"
  echo "PROBE_SAME_DEVICE=$([ "$(stat -c %d "$src")" = "$(stat -c %d "$dst")" ] && echo yes || echo no)"

  # `--path /dev/shm`: when /dev/shm is on another device than the worktree, the probe
  # crosses devices and must report unsupported with EXDEV (os error 18) and no warning.
  # Where they share a device the cross-device case is not applicable and is recorded so.
  local leftover_dirs=("$src" "$dst" "$work")
  if [ -d /dev/shm ]; then
    a ws vfs-probe --path /dev/shm >"$work/shm.txt" 2>"$work/shm.txt.err"
    cat "$work/shm.txt"
    cat "$work/shm.txt.err"
    grep -q '^CoW reflink supported: false (unsupported: ' "$work/shm.txt"
    if grep -q '^warning: reflink probe' "$work/shm.txt.err"; then
      echo "unexpected reflink warning for /dev/shm"
      return 1
    fi
    echo "SHM_FS=$(fs_type /dev/shm)"
    if [ "$(stat -c %d "$src")" != "$(stat -c %d /dev/shm)" ]; then
      if ! grep -q '^CoW reflink supported: false (unsupported: .*(os error 18)' "$work/shm.txt"; then
        echo "/dev/shm is on another device but the refusal is not EXDEV (os error 18)"
        return 1
      fi
      echo "SHM_CROSS_DEVICE=exercised"
    else
      echo "SHM_CROSS_DEVICE=not-applicable: the worktree and /dev/shm share a device"
    fi
    leftover_dirs+=(/dev/shm)
  else
    echo "SHM_CROSS_DEVICE=not-applicable: /dev/shm is absent"
  fi

  # No probe file may remain in any probed directory or the repository. Decide from
  # find's output, and treat a directory find could not read as unchecked (a failure).
  # Each directory once: the default destination is the smoke directory itself.
  local -A seen_dir=()
  local check_dirs=() d key
  for d in "${leftover_dirs[@]}"; do
    # A missing or failing realpath (an error under set -e) falls back to the literal path.
    key="$(realpath -m -- "$d" 2>/dev/null)" || key=""
    [ -n "$key" ] || key="$d"
    if [ -z "${seen_dir[$key]:-}" ]; then
      seen_dir[$key]=1
      check_dirs+=("$d")
    fi
  done
  local left find_rc=0
  left="$(find "${check_dirs[@]}" -maxdepth 1 -name '.arks-reflink-probe-*' -print 2>"$work/find.err")" || find_rc=$?
  if [ -n "$left" ]; then
    printf '%s\n' "$left"
    echo "probe files left behind"
    return 1
  fi
  if [ "$find_rc" -ne 0 ]; then
    cat "$work/find.err"
    echo "leftover check could not read every directory (find exit $find_rc)"
    return 1
  fi
  echo "LIVE_SMOKE=PASS"
}

# Permission-dependent targets again as an unprivileged user, in the same container.
# The image, Dockerfile, and compose file stay unchanged; setpriv ships in the image.
# The user gets its own home, cargo home (seeded with the registry the root stages
# fetched), and target directory in a fresh `mktemp -d` directory that is removed after
# the stage (and on exit); CARGO_BUILD_JOBS is kept.
NONROOT_UID=65534
NONROOT_BASE=""
NONROOT_STATE="not-run"
# A subshell body, so `set -e` stays inside it.
nonroot_prepare() (
  : "${NONROOT_BASE:?}"
  set -e
  set -x
  mkdir -p "$NONROOT_BASE/home" "$NONROOT_BASE/cargo-home" "$NONROOT_BASE/target"
  cargo_home="${CARGO_HOME:-/usr/local/cargo}"
  if [ -d "$cargo_home/registry" ]; then
    cp -a "$cargo_home/registry" "$NONROOT_BASE/cargo-home/"
  fi
  chown -R "$NONROOT_UID:$NONROOT_UID" "$NONROOT_BASE"
)
# Runs in the main shell (via stage): an empty base fails the stage, not the script.
as_nonroot() {
  if [ -z "$NONROOT_BASE" ]; then
    echo "as_nonroot: NONROOT_BASE is empty; not running $*" >&2
    return 1
  fi
  setpriv --reuid="$NONROOT_UID" --regid="$NONROOT_UID" --clear-groups -- \
    env HOME="$NONROOT_BASE/home" CARGO_HOME="$NONROOT_BASE/cargo-home" \
    CARGO_TARGET_DIR="$NONROOT_BASE/target" PATH="$PATH" "$@"
}

stage arks_vfs "1. arks-vfs tests (all targets)" arks-vfs.log \
  cargo test -p arks-vfs "${ONE_BY_ONE[@]}"
stage arks_g64_cli "2. arks ws vfs-probe CLI test (g64_ws_mount_and_fsmonitor_cli)" arks-g64-cli.log \
  cargo test -p arks --test g64_ws_mount_and_fsmonitor_cli "${ONE_BY_ONE[@]}"
stage arks_bin_unit "3. arks binary unit tests (clone_cow_helper, vfs-probe text)" arks-bin-unit.log \
  cargo test -p arks --bin arks -- --nocapture --test-threads=1 clone_cow_helper reflink_probe_text
stage arks_cli_e2e "4. arks integration suites through clone_cow_helper (${CLI_PRESENT[*]})" arks-cli-e2e.log \
  cargo test -p arks "${CLI_ARGS[@]}" "${ONE_BY_ONE[@]}"
echo "=== 5. Build Linux arks binary & run live smoke ===" | tee -a "$SUMMARY"
cargo build -p arks >"$EVIDENCE_DIR/live-smoke.log" 2>&1
BUILD_RC=$?
echo "cargo build -p arks exit=$BUILD_RC" | tee -a "$SUMMARY" "$EVIDENCE_DIR/live-smoke.log"
if [ "$BUILD_RC" -eq 0 ]; then
  (live_smoke) >>"$EVIDENCE_DIR/live-smoke.log" 2>&1
  RC[live_linux_smoke]=$?
else
  echo "build failed: the smoke does not run against a binary left in the target dir" >>"$EVIDENCE_DIR/live-smoke.log"
  RC[live_linux_smoke]=1
fi
echo "live_linux_smoke exit=${RC[live_linux_smoke]}" | tee -a "$SUMMARY"
tail -n 4 "$EVIDENCE_DIR/live-smoke.log"

if [ "$RUN_UID" -ne 0 ]; then
  NONROOT_STATE="not-needed: the run is already uid $RUN_UID"
elif ! command -v setpriv >/dev/null 2>&1; then
  NONROOT_STATE="gap: no privilege-drop tool (setpriv) in the image"
else
  NONROOT_STATE="ran as uid $NONROOT_UID via setpriv"
  echo "=== 6. Permission-dependent targets as uid $NONROOT_UID ===" | tee -a "$SUMMARY"
  NONROOT_BASE="$(mktemp -d "$TMP_DIR/arks-rp-nonroot-XXXXXX")" || NONROOT_BASE=""
  if [ -z "$NONROOT_BASE" ]; then
    # Never fall through to paths built from an empty base (they would land at /).
    NONROOT_STATE="failed: mktemp -d under the temp directory failed"
    echo "mktemp -d \"$TMP_DIR/arks-rp-nonroot-XXXXXX\" failed" >"$EVIDENCE_DIR/nonroot-prepare.log"
    RC[nonroot_prepare]=1
    echo "nonroot_prepare exit=1 (mktemp failed; uid $NONROOT_UID stages skipped)" | tee -a "$SUMMARY"
  else
    # shellcheck disable=SC2064
    trap "rm -rf -- $(printf '%q' "$NONROOT_BASE")" EXIT
    stage nonroot_prepare "6a. prepare uid $NONROOT_UID home, cargo home, and target" nonroot-prepare.log \
      nonroot_prepare
    if [ "${RC[nonroot_prepare]}" -eq 0 ]; then
      stage nonroot_arks_vfs "6b. arks-vfs reflink_probe + clone_precheck_equivalence as uid $NONROOT_UID" \
        nonroot-arks-vfs.log \
        as_nonroot cargo test -p arks-vfs --test reflink_probe --test clone_precheck_equivalence "${ONE_BY_ONE[@]}"
      stage nonroot_arks_g64_cli "6c. g64_ws_mount_and_fsmonitor_cli as uid $NONROOT_UID" nonroot-arks-g64-cli.log \
        as_nonroot cargo test -p arks --test g64_ws_mount_and_fsmonitor_cli "${ONE_BY_ONE[@]}"
    else
      NONROOT_STATE="failed: preparing the uid $NONROOT_UID directories failed"
    fi
    if [ -n "$NONROOT_BASE" ]; then
      rm -rf -- "$NONROOT_BASE"
    fi
    echo "nonroot_base_removed=$([ -e "$NONROOT_BASE" ] && echo no || echo yes)" | tee -a "$SUMMARY"
  fi
fi

stage g40_cleanroom_ip "7. G40 clean-room IP & subprocess check" g40-check.log \
  python3 -I verify/scripts/check-v2-cleanroom-license.py --receipt-out "$EVIDENCE_DIR/g40-check.json"

END_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "=== 8. Receipt ===" | tee -a "$SUMMARY"

export RP_RC_VFS="${RC[arks_vfs]}" RP_RC_G64="${RC[arks_g64_cli]}" RP_RC_BIN="${RC[arks_bin_unit]}"
export RP_RC_CLI="${RC[arks_cli_e2e]}" RP_RC_SMOKE="${RC[live_linux_smoke]}" RP_RC_G40="${RC[g40_cleanroom_ip]}"
export RP_RC_NR_PREP="${RC[nonroot_prepare]:-}" RP_RC_NR_VFS="${RC[nonroot_arks_vfs]:-}" RP_RC_NR_G64="${RC[nonroot_arks_g64_cli]:-}"
export RP_NONROOT_STATE="$NONROOT_STATE" RP_NONROOT_UID="$NONROOT_UID"
export RP_TARGET_PREEXISTING="$TARGET_PREEXISTING"
export RP_CLI_PRESENT="${CLI_PRESENT[*]}" RP_CLI_MISSING="${CLI_MISSING[*]}"
export RP_IN_DOCKER="$IN_DOCKER" RP_IN_DOCKER_SOURCE="$IN_DOCKER_SOURCE"
export RP_DIRTY="$DIRTY" RP_START="$START_TS" RP_END="$END_TS"
export RP_IMAGE_ID="${ARKS_RP_IMAGE_ID:-}" RP_IMAGE_SOURCE="${ARKS_RP_IMAGE_SOURCE:-}" RP_UID="$RUN_UID" RP_JOBS="${CARGO_BUILD_JOBS:-unset}"
export RP_TMP_FS="${TMP_FS:-unknown}" RP_TARGET_FS="${TARGET_FS:-unknown}" RP_WORKSPACE_FS="${WORKSPACE_FS:-unknown}"
export RP_SHM_FS="${SHM_FS:-absent}"
export RP_GIT_VER="$GIT_VER" RP_RUST_VER="$RUST_VER" RP_HEAD="$HEAD_SHA" RP_WS_VERSION="$WS_VERSION"
python3 -I - "$EVIDENCE_DIR" <<'PY'
import hashlib, json, os, pathlib, re, sys

E = os.environ
GIT_VER, RUST_VER, HEAD = E["RP_GIT_VER"], E["RP_RUST_VER"], E["RP_HEAD"]
CLI_PRESENT = E["RP_CLI_PRESENT"].split()
CLI_MISSING = E["RP_CLI_MISSING"].split()
UID = int(E["RP_UID"])
NR_UID = E["RP_NONROOT_UID"]

ev = pathlib.Path(sys.argv[1])
one = " -- --nocapture --test-threads=1"
smoke = (ev / "live-smoke.log").read_text(encoding="utf-8", errors="replace")
shm_cross = re.search(r"^SHM_CROSS_DEVICE=(.+)$", smoke, re.M)
shm_cross = shm_cross.group(1) if shm_cross else None
if shm_cross == "exercised":
    shm_scope = ("`--path /dev/shm` probes a destination on another device than the worktree and must report "
                 "unsupported with EXDEV (os error 18) and no warning")
else:
    shm_scope = (f"`--path /dev/shm` did not exercise a cross-device destination ({shm_cross or 'not reached'})")
# key: (exit code, log, scope, is a cargo test stage)
stages = {
    "arks_vfs": (E["RP_RC_VFS"], "arks-vfs.log", "cargo test -p arks-vfs" + one, True),
    "arks_g64_cli": (E["RP_RC_G64"], "arks-g64-cli.log",
                     "cargo test -p arks --test g64_ws_mount_and_fsmonitor_cli" + one, True),
    "arks_bin_unit": (E["RP_RC_BIN"], "arks-bin-unit.log",
                      "cargo test -p arks --bin arks -- --nocapture --test-threads=1 clone_cow_helper reflink_probe_text",
                      True),
    "arks_cli_e2e": (E["RP_RC_CLI"], "arks-cli-e2e.log",
                     "cargo test -p arks " + " ".join("--test " + s for s in CLI_PRESENT) + one, True),
    "live_linux_smoke": (E["RP_RC_SMOKE"], "live-smoke.log",
                         "cargo build -p arks, then the Linux arks binary in a fresh repository: `arks ws vfs-probe "
                         "--json` and text mode must agree; the default probe is a same-filesystem probe of the temp "
                         "directory (its filesystem and refusal recorded); " + shm_scope + "; no "
                         "`.arks-reflink-probe-*` file may remain in the probed directories, the repository, or "
                         "/dev/shm, and a directory find cannot read fails the check", False),
    "g40_cleanroom_ip": (E["RP_RC_G40"], "g40-check.log", "verify/scripts/check-v2-cleanroom-license.py", False),
}
if E["RP_RC_NR_PREP"]:
    stages["nonroot_prepare"] = (E["RP_RC_NR_PREP"], "nonroot-prepare.log",
                                 f"mktemp -d home, cargo home (registry copied), and target for uid {NR_UID}",
                                 False)
if E["RP_RC_NR_VFS"]:
    stages["nonroot_arks_vfs"] = (E["RP_RC_NR_VFS"], "nonroot-arks-vfs.log",
                                  f"as uid {NR_UID} (setpriv): cargo test -p arks-vfs --test reflink_probe "
                                  "--test clone_precheck_equivalence" + one, True)
if E["RP_RC_NR_G64"]:
    stages["nonroot_arks_g64_cli"] = (E["RP_RC_NR_G64"], "nonroot-arks-g64-cli.log",
                                      f"as uid {NR_UID} (setpriv): cargo test -p arks --test "
                                      "g64_ws_mount_and_fsmonitor_cli" + one, True)

# Test targets that must have run in the arks-vfs stage.
REQUIRED_VFS_TARGETS = ["reflink_probe", "reflink_fallback_record", "clone_precheck_equivalence"]
# Known self-skip messages: whether the whole test returned early or only a part of it.
SKIP_KINDS = [
    (re.compile(r"^skipping: running as root"), "whole"),
    (re.compile(r"^skipping: a 0555 directory is still writable"), "whole"),
    (re.compile(r"^skipping unwritable --path check:"), "partial"),
    (re.compile(r"^SKIP: host-gated /dev/fuse unavailable"), "partial"),
    (re.compile(r"^skipping cross-device part:"), "partial"),
    (re.compile(r"^skipping: /dev/shm is not a tmpfs mount"), "whole"),
    (re.compile(r"^skipping: cannot create a directory in /dev/shm"), "whole"),
    (re.compile(r"^skipping: the target directory shares a device with /dev/shm"), "whole"),
    (re.compile(r"^skipping: the test volume clones files"), "whole"),
    (re.compile(r"^skipping: this filesystem rejects O_TMPFILE"), "whole"),
]

# Permission-dependent checks: the test that skips as root, and the line it prints
# once its permission part actually runs, by the non-root suite that must print it.
RUN_MARKERS = {
    "destination_lstat_permission_error_fails_and_keeps_the_source":
        ("nonroot_arks_vfs", "ran: destination lstat permission check"),
    "unwritable_destination_is_indeterminate_and_leaves_no_files":
        ("nonroot_arks_vfs", "ran: unwritable destination check"),
    "g64_cli_vfs_probe_default_cow_and_mount_lifecycle":
        ("nonroot_arks_g64_cli", "ran: unwritable --path check"),
}

pat = re.compile(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
test_line = re.compile(r"^test (\S+) \.\.\. ")
skip_line = re.compile(r"(?i)\b(skipping\b|SKIP:)")
suites = {}
skips = []
markers_seen = {}
root_pass = nonroot_pass = total_fail = 0
for key, (code, log, scope, is_cargo) in stages.items():
    code = int(code)
    text = (ev / log).read_text(encoding="utf-8", errors="replace")
    entry = {"status": "PASS", "exit_code": code, "scope": scope, "log_file": log}
    problems = []
    if code != 0:
        problems.append(f"exit code {code}")
    hits = pat.findall(text)
    if hits:
        entry["tests_passed"] = sum(int(h[0]) for h in hits)
        entry["tests_failed"] = sum(int(h[1]) for h in hits)
        entry["tests_ignored"] = sum(int(h[2]) for h in hits)
        if key.startswith("nonroot_"):
            nonroot_pass += entry["tests_passed"]
        else:
            root_pass += entry["tests_passed"]
        total_fail += entry["tests_failed"]
    if is_cargo and entry.get("tests_passed", 0) == 0:
        problems.append("no test ran")
    if key == "arks_vfs":
        missing = [t for t in REQUIRED_VFS_TARGETS if not re.search(rf"Running tests/{t}\.rs", text)]
        entry["required_targets"] = REQUIRED_VFS_TARGETS
        if missing:
            problems.append("required test targets did not run: " + ", ".join(missing))
    if key == "arks_cli_e2e":
        entry["required_suites"] = CLI_PRESENT + CLI_MISSING
        if CLI_MISSING:
            entry["missing_suites"] = CLI_MISSING
            problems.append("missing suites: " + ", ".join(CLI_MISSING))
    if key == "live_linux_smoke":
        build = re.search(r"^cargo build -p arks exit=(\d+)$", text, re.M)
        entry["build_exit_code"] = int(build.group(1)) if build else None
    current = None
    seen = set()
    for raw in text.splitlines():
        m = test_line.match(raw)
        if m:
            current = m.group(1)
            rest = raw[m.end():]
        else:
            rest = raw
        if skip_line.search(rest):
            msg = rest.strip()
            kind = next((k for rx, k in SKIP_KINDS if rx.search(msg)), "unknown")
            skips.append({"suite": key, "test": current, "kind": kind, "message": msg})
        for test, (_, marker) in RUN_MARKERS.items():
            if current == test and marker in rest:
                seen.add(test)
    markers_seen[key] = seen
    if key.startswith("nonroot_") and is_cargo:
        wanted = sorted(t for t, (suite, _) in RUN_MARKERS.items() if suite == key)
        entry["required_run_markers"] = [RUN_MARKERS[t][1] for t in wanted]
        missing = [RUN_MARKERS[t][1] for t in wanted if t not in seen]
        if missing:
            problems.append("permission checks did not print their run marker: " + ", ".join(missing))
    if problems:
        entry["status"] = "FAIL"
        entry["problems"] = problems
    suites[key] = entry

# Checks skipped as root that printed their run marker in the unprivileged stage.
nonroot_ran = []
for sk in skips:
    if sk["test"] in RUN_MARKERS and not sk["suite"].startswith("nonroot_"):
        nr_key, marker = RUN_MARKERS[sk["test"]]
        if sk["test"] in markers_seen.get(nr_key, set()) and suites.get(nr_key, {}).get("status") == "PASS":
            nonroot_ran.append({"test": sk["test"], "skipped_as_root": sk["message"], "ran_in": nr_key,
                                "marker": marker})

in_docker = E["RP_IN_DOCKER"] == "true"
lock_digest = None
try:
    lock_text = pathlib.Path("verify/images.lock.json").read_text(encoding="utf-8")
    found = re.search(r'"name": "arks-verify-m1".*?"digest": "(sha256:[0-9a-f]+)"', lock_text, re.S)
    lock_digest = found.group(1) if found else None
except OSError:
    pass
probe_fs = re.search(r"^PROBE_SRC_FS=(\S*) PROBE_DST_FS=(\S*)$", smoke, re.M)
same_dev = re.search(r"^PROBE_SAME_DEVICE=(\w+)$", smoke, re.M)
reflink_json = re.search(r"^JSON_TEXT_AGREE=(\w+)$", smoke, re.M)
dirty = int(E["RP_DIRTY"] or 0)
ok = all(s["status"] == "PASS" for s in suites.values())
honesty = [
    "Scoped receipt: it covers the suites listed here, not the full workspace test matrix or gates G40-G70.",
    "A run with in_docker=false or dirty_source_paths>0 is advisory and is not a clean-room verification; "
    "in_docker_source=env means only ARKS_IN_DOCKER=1 claimed a container and the run is advisory as well.",
    "head_sha is the commit the run tested. The receipt is committed afterwards in a commit that only adds "
    ".spec/evidence/ files.",
    "tests_passed counts tests that skipped themselves; for nonroot_* suites it counts re-runs of root targets. "
    "self_skips lists every skip message with its test and whether the whole test or only a part of it was "
    "skipped. When the run is uid 0, the permission-dependent targets run again as an unprivileged user "
    "(nonroot_stage); nonroot_ran_previously_skipped lists only the skipped checks whose `ran:` marker that "
    "stage printed.",
    "The non-root stage re-runs targets the root stages already ran; it is not additional coverage. "
    "distinct_tests_passed counts each test once (the root stages); test_executions_passed adds the re-runs.",
    "Linux only. The filesystems recorded here decide which reflink branch runs: on a volume that refuses "
    "FICLONE (for example ext4, overlay, tmpfs) only the Unsupported and Indeterminate branches and the "
    "copy fallback are exercised; the Supported branch (Btrfs, XFS with reflink) is not covered by this "
    "receipt unless smoke_cow_reflink_supported is true.",
    "macOS (clonefile) and Windows (ReFS duplicate extents, NTFS refusals) are not covered by this receipt; "
    "results for them come from host runs and CI and are advisory.",
    "docker_image_matches_lock=false means the local image differs from the digest in verify/images.lock.json; "
    "the toolchain versions actually used are the ones recorded in this receipt.",
]
NR_STATE = E["RP_NONROOT_STATE"]
if NR_STATE.startswith(("gap:", "failed:")):
    honesty.append("The permission-dependent checks did not run in this receipt (" + NR_STATE + "); the "
                   "root skips listed in self_skips stand.")
if E["RP_TARGET_PREEXISTING"] == "true":
    honesty.append("The cargo target directory already held build output when the run started (a persistent "
                   "volume); cargo rebuilt what changed, and the smoke fails if `cargo build -p arks` fails.")
receipt = {
    "gate": "Reflink-Probe-And-Fallback-v2.2.5",
    "program": "arks v2.0 ADR 20261221071212 Decision 10 step (a): issues #1149 (real reflink probe) "
    "and #1150 (per-device-pair reflink fallback record)",
    "status": "PASS" if ok else "FAIL",
    "in_docker": in_docker,
    "in_docker_source": E["RP_IN_DOCKER_SOURCE"],
    "docker_image": "arks-verify-m1:0.1.0" if in_docker else None,
    "docker_image_id": E["RP_IMAGE_ID"] or None,
    "docker_image_source": E["RP_IMAGE_SOURCE"] or None,
    "docker_image_lock_digest": lock_digest,
    "docker_image_matches_lock": bool(E["RP_IMAGE_ID"]) and E["RP_IMAGE_ID"] == lock_digest,
    "started_at": E["RP_START"],
    "finished_at": E["RP_END"],
    "git_version": GIT_VER,
    "rustc_version": RUST_VER,
    "head_sha": HEAD,
    "dirty_source_paths": dirty,
    "workspace_version": E["RP_WS_VERSION"],
    "uid": UID,
    "cargo_build_jobs": E["RP_JOBS"],
    "cargo_target_preexisting": E["RP_TARGET_PREEXISTING"] == "true",
    "filesystems": {
        "tmp": E["RP_TMP_FS"],
        "cargo_target": E["RP_TARGET_FS"],
        "workspace": E["RP_WORKSPACE_FS"],
        "dev_shm": E["RP_SHM_FS"],
        "smoke_probe_source": probe_fs.group(1) if probe_fs else None,
        "smoke_probe_destination": probe_fs.group(2) if probe_fs else None,
        "smoke_probe_same_device": (same_dev.group(1) == "yes") if same_dev else None,
        "smoke_dev_shm_cross_device": shm_cross,
    },
    "smoke_cow_reflink_supported": (reflink_json.group(1) == "true") if reflink_json else None,
    "cli_suites_run": CLI_PRESENT,
    "nonroot_stage": NR_STATE,
    "nonroot_ran_previously_skipped": nonroot_ran,
    "suites": suites,
    "self_skips": skips,
    "totals": {
        "root_tests_passed": root_pass,
        "nonroot_reruns_passed": nonroot_pass,
        "distinct_tests_passed": root_pass,
        "test_executions_passed": root_pass + nonroot_pass,
        "total_failed": total_fail,
        "self_skipped": len(skips),
    },
    "honesty_notes": honesty,
}
(ev / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")

if NR_STATE.startswith(("gap:", "failed:")):
    permission_sentence = f"The permission-dependent checks did not run ({NR_STATE})."
elif NR_STATE.startswith("not-needed"):
    permission_sentence = "The run was not uid 0, so the permission-dependent checks ran in the main stages."
else:
    permission_sentence = (f"{len(nonroot_ran)} root-skipped permission checks printed their run marker as "
                           f"uid {NR_UID}.")
def md(value):
    """Index text for a value, with JSON spelling for booleans and null."""
    return json.dumps(value) if isinstance(value, bool) or value is None else str(value)


stamp = ev.name.split("-", 1)[0]
names = sorted(p.name for p in ev.iterdir() if p.is_file() and p.name != "index.evidence.md")
lines = [
    "---",
    f"id: evidence:root/{stamp}",
    "title: Reflink Probe And Fallback Docker Clean-Room Receipt",
    "status: active",
    "created: " + E["RP_END"],
    "updated: " + E["RP_END"],
    "tags: [evidence, clean-room, vfs, reflink, workspace]",
    "rel:",
    "  depends_on: [adr:root/20261221071212, sot:root/product-verification-clean-room]",
    "files:",
]
for n in names:
    data = (ev / n).read_bytes()
    lines.append(f"  - {{path: {n}, sha256: {hashlib.sha256(data).hexdigest()}, bytes: {len(data)}, store: repo}}")
lines += [
    "---",
    "",
    "# Reflink Probe And Fallback Docker Clean-Room Receipt",
    "",
    f"Scoped Linux {'Docker' if in_docker else 'host (advisory)'} run (`in_docker={md(in_docker)}`, `{GIT_VER}`, `{RUST_VER}`, `HEAD {HEAD}`, "
    f"uid {UID}) for issues #1149 and #1150: **{receipt['status']}**, {root_pass} tests passed"
    + (f" ({nonroot_pass} re-run as uid {NR_UID})" if nonroot_pass else "")
    + f", {total_fail} failed, {len(skips)} self-skips listed in "
    f"`receipt.json`. " + permission_sentence,
    "",
    "Filesystems: " + ", ".join(f"{k} `{md(v)}`" for k, v in receipt["filesystems"].items()) + ".",
    "",
    "Produced by `verify/scripts/run-v225-reflink-probe-and-fallback-cleanroom.sh`. It covers the suites named "
    "in `receipt.json` on Linux only; it does not cover the reflink Supported branch unless the smoke reports "
    "it, nor macOS or Windows.",
    "",
]
for key, entry in suites.items():
    lines.append(f"- `{entry['log_file']}`: {entry['scope']} ({entry['status']})")
(ev / "index.evidence.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
print(json.dumps({"status": receipt["status"], "totals": receipt["totals"]}))
sys.exit(0 if ok else 1)
PY
FINAL=$?
echo "receipt=$EVIDENCE_DIR/receipt.json exit=$FINAL"
exit $FINAL
