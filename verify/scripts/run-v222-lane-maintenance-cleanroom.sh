#!/usr/bin/env bash
# Lane maintenance Docker clean-room runner (issues #898-#906 and follow-ups #927-#929).
#
# Stages:
#   1/6  arks-kinetic unit tests
#   2/6  arks-revset unit + integration tests (lane()/lanes() and the differential oracle)
#   3/6  arks CLI integration suites that cover the maintenance issues
#   4/6  live smoke with the Linux arks binary, checked by stock git fsck
#   5/6  G40 clean-room IP / license / subprocess audit
#   6/6  receipt.json + index.evidence.md
#
# Designed to run inside the clean-room image `arks-verify-m1:0.1.0`. A host run
# is recorded with `in_docker: false` and is advisory only.
# Overrides: CARGO_HOME, CARGO_TARGET_DIR, ARKS_LM_EVIDENCE_DIR.
# Pass the image id from the host (`-e ARKS_LM_IMAGE_ID=$(docker inspect ... --format '{{.Id}}')`)
# so the receipt can compare it with `verify/images.lock.json`.
#
# Run it with the temp directory on tmpfs (`docker run --tmpfs /tmp:exec,size=6g ...`):
# on the container overlay filesystem the timing-sensitive lock and lease tests exceed
# their wait bounds. The receipt records the filesystem in `tmp_filesystem`.
set -uo pipefail

export PATH="/usr/local/cargo/bin:/opt/cargo/bin:${HOME:-/root}/.cargo/bin:$PATH"
if [ -n "${CARGO_HOME:-}" ]; then
  export PATH="${CARGO_HOME}/bin:$PATH"
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT" || exit 2

TIMESTAMP_UTC="$(date -u +%Y%m%d%H%M%S)"
EVIDENCE_DIR="${ARKS_LM_EVIDENCE_DIR:-.spec/evidence/${TIMESTAMP_UTC}-v222-lane-maintenance}"
mkdir -p "$EVIDENCE_DIR"

IN_DOCKER="false"
if [ -f "/.dockerenv" ] || [ "${ARKS_IN_DOCKER:-0}" = "1" ]; then
  IN_DOCKER="true"
fi

GIT_VER="$(git --version 2>/dev/null || echo unavailable)"
RUST_VER="$(rustc --version 2>/dev/null || echo unavailable)"
HEAD_SHA="$(git -c safe.directory="$REPO_ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo unknown)"
DIRTY="$(git -c safe.directory="$REPO_ROOT" status --porcelain --untracked-files=no -- crates Cargo.toml Cargo.lock 2>/dev/null | wc -l | tr -d ' ')"
WS_VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
START_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
TMP_FS="$(df -T "${TMPDIR:-/tmp}" 2>/dev/null | awk 'NR==2 {print $2}')"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

SUMMARY="$EVIDENCE_DIR/summary.log"
{
  echo "=== Lane Maintenance Clean-Room Environment ==="
  echo "in_docker=$IN_DOCKER"
  echo "git=$GIT_VER"
  echo "rustc=$RUST_VER"
  echo "head=$HEAD_SHA"
  echo "dirty_source_paths=$DIRTY"
  echo "workspace_version=$WS_VERSION"
  echo "tmp_filesystem=${TMP_FS:-unknown}"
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

# CLI suites for the maintenance issues; only the ones present in this tree run.
CLI_SUITES=(
  kinetic_lanes_cli
  kinetic_lanes_concurrent_and_swarm
  lane_landed_base
  lane_revset_spelling
  lane_commit_hook_restage
  swarm_integrate_skip_landed
  history_trailer_off
  lane_retire
  share_cache_workspace_links
  stash_reflog_selector
  git_index_file_env
  lane_landed_marker
  lane_stale_state
  lane_keeps_user_staging
)
CLI_ARGS=()
CLI_PRESENT=()
for s in "${CLI_SUITES[@]}"; do
  if [ -f "crates/arks/tests/$s.rs" ]; then
    CLI_ARGS+=(--test "$s")
    CLI_PRESENT+=("$s")
  fi
done

live_smoke() {
  set -e
  set -x
  local bin="$TARGET_DIR/debug/arks"
  test -x "$bin"
  local work
  work="$(mktemp -d /tmp/lane-maint-smoke-XXXXXX)"
  export GIT_AUTHOR_NAME="Smoke" GIT_AUTHOR_EMAIL="smoke@example.com"
  export GIT_COMMITTER_NAME="Smoke" GIT_COMMITTER_EMAIL="smoke@example.com"
  export ARKS_ACTOR="smoke"
  a() { ARKS_PERSONALITY=arks "$bin" "$@"; }
  g() { ARKS_PERSONALITY=git "$bin" "$@"; }

  mkdir -p "$work/repo/pkg-a" "$work/repo/pkg-b"
  cd "$work/repo"
  seq 1 40 >pkg-a/x
  seq 1 40 >pkg-b/x
  a init -b main
  a add -A
  a commit -m init
  a kinetic enable
  a config arks.history.trailer off
  a lane create la
  a lane create lb

  # Two lanes commit disjoint files (#898 refusal text and #901 trailer are covered here).
  echo a2 >>pkg-a/x
  a lane assign pkg-a/x --lane la
  a lane commit la -m "feat: lane a"
  echo b2 >>pkg-b/x
  a lane assign pkg-b/x --lane lb
  a lane commit lb -m "feat: lane b"

  # #906: lane heads are revisions; #901: no trailer when the mode is off.
  local la_head
  la_head="$(a lane list --json | python3 -I -c 'import json,sys; print(next(l["head_commit_oid"] for l in json.load(sys.stdin) if l["name"]=="la"))')"
  test "${#la_head}" -ge 40
  test "$(a revset 'lane(la)' --json | grep -c "$la_head")" -ge 1
  a revset 'lanes()' --json
  if g log -1 --format=%B "$la_head" | grep -qi '^Change-Id:'; then
    echo "trailer present although arks.history.trailer is off"
    return 1
  fi
  git -c safe.directory='*' fsck --full --strict

  # #927: stash selectors resolve as revisions.
  if [ -f "$REPO_ROOT/crates/arks/tests/stash_reflog_selector.rs" ]; then
    echo scratch >scratch.txt
    g add scratch.txt
    g stash push -m smoke
    test "$(g log -1 --format=%H 'stash@{0}')" = "$(g rev-parse refs/stash)"
    g stash drop
  fi

  # #928: an alternate index leaves the checkout's index alone.
  if [ -f "$REPO_ROOT/crates/arks/tests/git_index_file_env.rs" ]; then
    echo alt >alt.txt
    GIT_INDEX_FILE="$work/alt-index" g add alt.txt
    test "$(GIT_INDEX_FILE="$work/alt-index" g ls-files)" = "alt.txt"
    if g ls-files | grep -qx alt.txt; then
      echo "alt.txt reached the default index"
      return 1
    fi
    rm alt.txt
  fi

  # #899/#902/#904: the lane's commit lands in HEAD, the base advances, the lane retires.
  g reset --mixed "$la_head"
  a lane status
  a lane retire la --json
  if a lane list --json | grep -q '"name": *"la"'; then
    echo "lane la still listed after retire"
    return 1
  fi
  git -c safe.directory='*' fsck --full --strict
  echo "LIVE_SMOKE=PASS"
}

stage arks_kinetic_unit "1. arks-kinetic unit tests" arks-kinetic-unit.log \
  cargo test -p arks-kinetic --lib
stage arks_revset "2. arks-revset unit + integration tests" arks-revset.log \
  cargo test -p arks-revset
stage arks_cli_e2e "3. arks CLI integration suites (${CLI_PRESENT[*]})" arks-cli-e2e.log \
  cargo test -p arks "${CLI_ARGS[@]}"
echo "=== 4. Build Linux arks binary & run live smoke ===" | tee -a "$SUMMARY"
cargo build -p arks >"$EVIDENCE_DIR/live-smoke.log" 2>&1
(live_smoke) >>"$EVIDENCE_DIR/live-smoke.log" 2>&1
RC[live_linux_smoke]=$?
echo "live_linux_smoke exit=${RC[live_linux_smoke]}" | tee -a "$SUMMARY"
tail -n 4 "$EVIDENCE_DIR/live-smoke.log"
stage g40_cleanroom_ip "5. G40 clean-room IP & subprocess check" g40-check.log \
  python3 -I verify/scripts/check-v2-cleanroom-license.py --receipt-out "$EVIDENCE_DIR/g40-check.json"

END_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "=== 6. Receipt ===" | tee -a "$SUMMARY"

export LM_RC_KINETIC="${RC[arks_kinetic_unit]}" LM_RC_REVSET="${RC[arks_revset]}" LM_RC_CLI="${RC[arks_cli_e2e]}"
export LM_RC_SMOKE="${RC[live_linux_smoke]}" LM_RC_G40="${RC[g40_cleanroom_ip]}"
export LM_CLI_PRESENT="${CLI_PRESENT[*]}" LM_IN_DOCKER="$IN_DOCKER" LM_DIRTY="$DIRTY" LM_START="$START_TS" LM_END="$END_TS"
export LM_IMAGE_ID="${ARKS_LM_IMAGE_ID:-}"
export LM_TMP_FS="${TMP_FS:-unknown}"
export LM_GIT_VER="$GIT_VER" LM_RUST_VER="$RUST_VER" LM_HEAD="$HEAD_SHA" LM_WS_VERSION="$WS_VERSION"
python3 -I - "$EVIDENCE_DIR" <<'PY'
import hashlib, json, os, pathlib, re, sys

E = os.environ
GIT_VER, RUST_VER, HEAD = E["LM_GIT_VER"], E["LM_RUST_VER"], E["LM_HEAD"]
CLI_PRESENT = E["LM_CLI_PRESENT"].split()

ev = pathlib.Path(sys.argv[1])
rc = {
    "arks_kinetic_unit": int(E["LM_RC_KINETIC"]),
    "arks_revset": int(E["LM_RC_REVSET"]),
    "arks_cli_e2e": int(E["LM_RC_CLI"]),
    "live_linux_smoke": int(E["LM_RC_SMOKE"]),
    "g40_cleanroom_ip": int(E["LM_RC_G40"]),
}
logs = {
    "arks_kinetic_unit": "arks-kinetic-unit.log",
    "arks_revset": "arks-revset.log",
    "arks_cli_e2e": "arks-cli-e2e.log",
    "live_linux_smoke": "live-smoke.log",
    "g40_cleanroom_ip": "g40-check.log",
}
scopes = {
    "arks_kinetic_unit": "cargo test -p arks-kinetic --lib",
    "arks_revset": "cargo test -p arks-revset",
    "arks_cli_e2e": "cargo test -p arks " + " ".join("--test " + s for s in CLI_PRESENT),
    "live_linux_smoke": "Linux arks binary: disjoint lane commits, lane()/lanes() revisions, trailer off, "
    "stash selector and alternate index when present, lane base advance and retire, stock git fsck --full --strict",
    "g40_cleanroom_ip": "verify/scripts/check-v2-cleanroom-license.py",
}
pat = re.compile(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
suites = {}
total_pass = total_fail = 0
for key, log in logs.items():
    text = (ev / log).read_text(encoding="utf-8", errors="replace")
    entry = {"status": "PASS" if rc[key] == 0 else "FAIL", "exit_code": rc[key], "scope": scopes[key], "log_file": log}
    hits = pat.findall(text)
    if hits:
        entry["tests_passed"] = sum(int(h[0]) for h in hits)
        entry["tests_failed"] = sum(int(h[1]) for h in hits)
        entry["tests_ignored"] = sum(int(h[2]) for h in hits)
        total_pass += entry["tests_passed"]
        total_fail += entry["tests_failed"]
    suites[key] = entry
in_docker = E["LM_IN_DOCKER"] == "true"
lock_digest = None
try:
    lock_text = pathlib.Path("verify/images.lock.json").read_text(encoding="utf-8")
    found = re.search(r'"name": "arks-verify-m1".*?"digest": "(sha256:[0-9a-f]+)"', lock_text, re.S)
    lock_digest = found.group(1) if found else None
except OSError:
    pass
dirty = int(E["LM_DIRTY"] or 0)
ok = all(v == 0 for v in rc.values())
receipt = {
    "gate": "Lane-Maintenance-v2.2.2",
    "program": "arks v2.0 Kinetic lane maintenance: issues #898-#906 and follow-ups #927-#929",
    "status": "PASS" if ok else "FAIL",
    "in_docker": in_docker,
    "docker_image": "arks-verify-m1:0.1.0" if in_docker else None,
    "docker_image_id": E["LM_IMAGE_ID"] or None,
    "docker_image_lock_digest": lock_digest,
    "docker_image_matches_lock": bool(E["LM_IMAGE_ID"]) and E["LM_IMAGE_ID"] == lock_digest,
    "started_at": E["LM_START"],
    "finished_at": E["LM_END"],
    "git_version": GIT_VER,
    "rustc_version": RUST_VER,
    "head_sha": HEAD,
    "dirty_source_paths": dirty,
    "workspace_version": E["LM_WS_VERSION"],
    "tmp_filesystem": E["LM_TMP_FS"],
    "cli_suites_run": CLI_PRESENT,
    "suites": suites,
    "totals": {"cleanroom_tests_passed": total_pass, "total_failed": total_fail},
    "honesty_notes": [
        "Scoped receipt: it covers the suites listed here, not the full workspace test matrix or gates G40-G70.",
        "A run with in_docker=false or dirty_source_paths>0 is advisory and is not a clean-room verification.",
        "Windows and macOS behavior is covered by host CI only, not by this receipt.",
        "docker_image_matches_lock=false means the local image was rebuilt after verify/images.lock.json was last "
        "refreshed; the toolchain versions actually used are the ones recorded in this receipt.",
        "Test repositories live under the temp directory. On the container overlay filesystem the timing-sensitive "
        "lock and lease tests in kinetic_lanes_concurrent_and_swarm exceed their wait bounds, so the run mounts "
        "the temp directory as tmpfs (see tmp_filesystem).",
    ],
}
(ev / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")

stamp = ev.name.split("-", 1)[0]
names = sorted(p.name for p in ev.iterdir() if p.is_file() and p.name != "index.evidence.md")
lines = [
    "---",
    f"id: evidence:root/{stamp}",
    "title: Lane Maintenance Docker Clean-Room Receipt",
    "status: active",
    "created: " + E["LM_END"],
    "updated: " + E["LM_END"],
    "tags: [evidence, clean-room, kinetic, virtual-lanes, maintenance]",
    "rel:",
    "  depends_on: [sot:root/arks-kinetic-virtual-lanes, sot:root/product-verification-clean-room]",
    "files:",
]
for n in names:
    data = (ev / n).read_bytes()
    lines.append(f"  - {{path: {n}, sha256: {hashlib.sha256(data).hexdigest()}, bytes: {len(data)}, store: repo}}")
lines += [
    "---",
    "",
    "# Lane Maintenance Docker Clean-Room Receipt",
    "",
    f"Scoped Linux Docker run (`in_docker={str(in_docker).lower()}`, `{GIT_VER}`, `{RUST_VER}`, `HEAD {HEAD}`) "
    f"for issues #898-#906 and follow-ups #927-#929: **{receipt['status']}**, "
    f"{total_pass} tests passed, {total_fail} failed.",
    "",
    "Produced by `verify/scripts/run-v222-lane-maintenance-cleanroom.sh`. It covers the suites named in "
    "`receipt.json` only; it is not a full-matrix or G40-G70 receipt.",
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
