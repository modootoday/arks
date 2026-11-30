#!/usr/bin/env bash
# Gates G55-G60 Docker Clean-Room Verification Runner:
# Certifies arks v2.0 Kinetic Engine Completeness & Integrity R&D Verification
# (.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md):
#   - Step 1/7: G40 clean-room IP / license / subprocess audit
#   - Step 2/7: v2.0 production zero-unwrap / zero-stub / zero-Hangul audit
#   - Step 3/7: Live OSV.dev RustSec / CVE audit on Cargo.lock (strict by default)
#   - Step 4/7: Optional --features vfs workspace build & G59 VFS suite
#   - Step 5/7: Authoritative G55-G58 & G60 clean-room gate suites (stock git 2.39.5)
#   - Step 6/7: v1.x & v2.0 zero-regression verification + strict public-surface drift check
#   - Step 7/7: Immutable receipt.json & report.md generation (workspace version frozen at 1.3.0)
#
# Designed to execute inside Docker clean-room image `arks-verify-m1:0.1.0` (`git version 2.39.5`).
# Supports CARGO_HOME, CARGO_TARGET_DIR, ARKS_G60_EVIDENCE_DIR, and ARKS_ALLOW_OFFLINE_OSV overrides.
set -euo pipefail

export PATH="/usr/local/cargo/bin:/opt/cargo/bin:${HOME:-/root}/.cargo/bin:$PATH"
if [ -n "${CARGO_HOME:-}" ]; then
  export CARGO_HOME
  export PATH="${CARGO_HOME}/bin:$PATH"
fi
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  export CARGO_TARGET_DIR
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

TIMESTAMP_UTC="$(date -u +%Y%m%d%H%M%S)"
EVIDENCE_DIR="${ARKS_G60_EVIDENCE_DIR:-.spec/evidence/${TIMESTAMP_UTC}-v200-g55-g60-kinetic-integrity}"
mkdir -p "$EVIDENCE_DIR"

IN_DOCKER="false"
if [ -f "/.dockerenv" ] || [ "${ARKS_IN_DOCKER:-0}" = "1" ]; then
  IN_DOCKER="true"
fi

DEV_FUSE_AVAILABLE="false"
if test -r /dev/fuse -a -w /dev/fuse; then
  DEV_FUSE_AVAILABLE="true"
fi

GIT_VER="$(git --version 2>/dev/null || echo unavailable)"
RUST_VER="$(rustc --version 2>/dev/null || echo unavailable)"
HEAD_SHA="$(git -c safe.directory="$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
START_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

echo "[G55-G60] Starting Kinetic Engine Completeness & Integrity Clean-Room Verification"
echo "[G55-G60]   in_docker=$IN_DOCKER dev_fuse_available=$DEV_FUSE_AVAILABLE head=$HEAD_SHA"
echo "[G55-G60]   git=$GIT_VER rustc=$RUST_VER"
echo "[G55-G60]   cargo_home=${CARGO_HOME:-<default>} cargo_target_dir=${CARGO_TARGET_DIR:-<default>}"
echo "[G55-G60]   evidence_dir=$EVIDENCE_DIR"

echo "[G55-G60 1/7] Running G40 Clean-Room IP / License / Subprocess Audit..."
python3 -I verify/scripts/check-v2-cleanroom-license.py \
  --receipt-out "$EVIDENCE_DIR/g40-check.json"

echo "[G55-G60 2/7] Running Production Zero-Unwrap / Zero-Stub / Zero-Hangul Audit..."
python3 -I - <<'PY' | tee "$EVIDENCE_DIR/prod-hygiene-audit.txt"
import pathlib
import re
import sys

v2_paths = [
    "crates/arks-kinetic/src",
    "crates/arks-revset/src",
    "crates/arks-vfs/src",
    "crates/arks-protocol/src/kinetic_v1.rs",
    "crates/arks-remote/src/kinetic.rs",
    "crates/arks-hub/src/stack.rs",
    "crates/arks-server/src/ref_gate.rs",
    "crates/arks-server/src/push_onto.rs",
    "crates/arks-server/src/fabric.rs",
    "crates/arks-server/src/web_ui/stacks.rs",
    "crates/arks-server/src/web_ui/kinetic_ui.rs",
    "crates/arks-server/src/web_ui/kinetic_api.rs",
    "crates/arks/src/cmd/kinetic",
]

pat = re.compile(r"\.unwrap\(\)|\.expect\(|todo!\(|unimplemented!\(|NotImplemented")
hangul_pat = re.compile(r"[\uAC00-\uD7A3\u1100-\u11FF\u3130-\u318F]")

missing_paths = []
hits = []
hangul_hits = []
files_scanned = 0

for p in v2_paths:
    pp = pathlib.Path(p)
    if not pp.exists():
        missing_paths.append(p)
        continue
    files = [pp] if pp.is_file() else sorted(pp.rglob("*.rs"))
    for f in files:
        files_scanned += 1
        text = f.read_text(encoding="utf-8")
        if hangul_pat.search(text):
            hangul_hits.append(str(f))
        lines = text.splitlines()
        in_test = False
        brace = 0
        pending = False
        for i, line in enumerate(lines, 1):
            st = line.strip()
            if not in_test:
                if st.startswith("#[cfg(test)]"):
                    pending = True
                    continue
                if pending:
                    if "{" in line:
                        in_test = True
                        brace = line.count("{") - line.count("}")
                        if brace <= 0:
                            in_test = False
                        pending = False
                        continue
                    if st.endswith(";"):
                        pending = False
                        continue
                    if st.startswith("#["):
                        continue
                    pending = False
                code = line.split("//", 1)[0]
                if pat.search(code):
                    hits.append(f"{f}:{i}: {line.strip()}")
            else:
                brace += line.count("{") - line.count("}")
                if brace <= 0:
                    in_test = False

print(f"V2_PROD_FILES_SCANNED={files_scanned}")
print(f"V2_PROD_MISSING_PATHS={len(missing_paths)}")
print(f"V2_PROD_UNWRAP_TODO_HITS={len(hits)}")
print(f"V2_PROD_HANGUL_HITS={len(hangul_hits)}")
for m in missing_paths:
    print("  MISSING:", m)
for h in hits:
    print(" ", h)
for h in hangul_hits:
    print("  HANGUL:", h)
if missing_paths or hits or hangul_hits or files_scanned == 0:
    sys.exit(1)
PY

echo "[G55-G60 3/7] Running Live OSV.dev RustSec / CVE Audit on Cargo.lock..."
python3 -I - "$EVIDENCE_DIR/osv-audit.json" "${ARKS_ALLOW_OFFLINE_OSV:-0}" <<'PY'
import json
import pathlib
import re
import sys
import time
import urllib.request

out_path = pathlib.Path(sys.argv[1])
allow_offline = sys.argv[2] == "1"

lock_text = pathlib.Path("Cargo.lock").read_text(encoding="utf-8")
pkgs = []
for blk in lock_text.split("[[package]]")[1:]:
    m_name = re.search(r'^name = "([^"]+)"', blk, re.M)
    m_ver = re.search(r'^version = "([^"]+)"', blk, re.M)
    m_src = re.search(r'^source = "registry\+([^"]+)"', blk, re.M)
    if m_name and m_ver and m_src and "crates.io" in m_src.group(1):
        pkgs.append((m_name.group(1), m_ver.group(1)))

if not pkgs:
    print("FAIL: parsed 0 crates.io packages from Cargo.lock", file=sys.stderr)
    sys.exit(1)

vulns = []
chunk_size = 500
last_error = None

for start in range(0, len(pkgs), chunk_size):
    batch = pkgs[start : start + chunk_size]
    queries = [
        {"package": {"name": name, "ecosystem": "crates.io"}, "version": ver}
        for name, ver in batch
    ]
    payload = json.dumps({"queries": queries}).encode("utf-8")
    data = None
    for attempt in range(1, 3):
        try:
            req = urllib.request.Request(
                "https://api.osv.dev/v1/querybatch",
                data=payload,
                headers={
                    "Content-Type": "application/json",
                    "User-Agent": "arks-cleanroom-osv-audit/1.0",
                },
            )
            with urllib.request.urlopen(req, timeout=30) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            last_error = None
            break
        except Exception as exc:
            last_error = f"{type(exc).__name__}: {exc}"
            if attempt < 2:
                time.sleep(2)
    if last_error is not None or data is None:
        if allow_offline:
            out = {
                "status": "SKIP_OFFLINE",
                "mode": "offline_override",
                "packages_audited": 0,
                "packages_in_lockfile": len(pkgs),
                "vulns_found": None,
                "vulns": [],
                "error": last_error or "unknown OSV query failure",
            }
            out_path.write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")
            print(
                f"[G55-G60 3/7] WARN: OSV.dev query unavailable ({last_error}); "
                "continuing only because ARKS_ALLOW_OFFLINE_OSV=1 was explicitly set.",
                file=sys.stderr,
            )
            sys.exit(0)
        out = {
            "status": "ERROR",
            "mode": "live",
            "packages_audited": 0,
            "packages_in_lockfile": len(pkgs),
            "vulns_found": None,
            "vulns": [],
            "error": last_error or "unknown OSV query failure",
        }
        out_path.write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")
        print(
            f"FAIL: Live OSV.dev CVE audit failed closed ({last_error}). "
            "Pass ARKS_ALLOW_OFFLINE_OSV=1 only for non-authoritative offline dry runs.",
            file=sys.stderr,
        )
        sys.exit(1)

    results = data.get("results")
    if not isinstance(results, list) or len(results) != len(batch):
        print(
            f"FAIL: OSV.dev querybatch returned mismatched result count "
            f"(expected {len(batch)}, got {len(results) if isinstance(results, list) else type(results).__name__})",
            file=sys.stderr,
        )
        sys.exit(1)

    for (name, ver), res in zip(batch, results):
        for vuln in res.get("vulns", []):
            vulns.append({"package": name, "version": ver, "id": vuln.get("id")})

out = {
    "status": "PASS" if not vulns else "FAIL",
    "mode": "live",
    "packages_audited": len(pkgs),
    "vulns_found": len(vulns),
    "vulns": vulns,
}
out_path.write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")

if vulns:
    print(f"FAIL: OSV.dev audit found {len(vulns)} vulnerability(ies):", file=sys.stderr)
    print(json.dumps(vulns, indent=2), file=sys.stderr)
    sys.exit(1)

print(f"[G55-G60 3/7] OSV.dev PASS (mode=live, packages={len(pkgs)}, vulns=0)")
PY

echo "[G55-G60 4/7] Running Optional --features vfs Build & G59 VFS Suite..."
{
  cargo check --workspace --features vfs --all-targets
  cargo test -p arks-vfs --all-targets
  cargo test -p arks --features vfs --test g44_ws_cli
} 2>&1 | tee "$EVIDENCE_DIR/g59-vfs.log"

echo "[G55-G60 5/7] Running Authoritative G55-G58 & G60 Clean-Room Gate Suites..."

echo "[G55-G60 5/7 -> G55] Storage durability, crash-consistency & pin/epoch-safe K-Journal GC..."
{
  cargo test -p arks-kinetic --lib
  cargo test -p arks-kinetic --test g55_crash_and_corruption_integrity
} 2>&1 | tee "$EVIDENCE_DIR/g55-durability.log"

echo "[G55-G60 5/7 -> G56] DirstateV2 racy-git elimination, full stat identity & special entries..."
cargo test -p arks-kinetic --test g56_dirstate_racy_git_and_special_entries \
  2>&1 | tee "$EVIDENCE_DIR/g56-dirstate.log"

echo "[G55-G60 5/7 -> G57] K-Merge algebraic completeness, rename/copy detection & property fuzzing..."
cargo test -p arks-kinetic --test g57_kmerge_algebraic_laws_and_renames \
  2>&1 | tee "$EVIDENCE_DIR/g57-kmerge.log"

echo "[G55-G60 5/7 -> G58] K-DAG & arks-revset differential equivalence, 0-FN Bloom & 100k scale..."
{
  cargo test -p arks-kinetic --test g58_kdag_oracle_and_scale --test g45_monorepo_kdag_scale
  cargo test -p arks-revset --all-targets
} 2>&1 | tee "$EVIDENCE_DIR/g58-kdag-revset.log"

echo "[G55-G60 5/7 -> G60] Long-horizon mixed Git <-> Kinetic <-> Notes <-> Serve state-machine chaos oracle..."
cargo test -p arks --test g60_kinetic_state_machine_chaos_oracle \
  2>&1 | tee "$EVIDENCE_DIR/g60-chaos-oracle.log"

echo "[G55-G60 6/7] Running v1.x & v2.0 Zero-Regression Clean-Room Verification..."
{
  cargo test -p arks-kinetic \
    --test g41_dual_plane_fsck \
    --test g42_algebraic_mvcc_stress \
    --test g44_100agent_workspace_scale
  cargo test -p arks \
    --test g43_kinetic_ux_and_personality \
    --test g46_fabric_and_push_onto \
    --test g47_stacked_pr_and_ui_security \
    --test g48_autonomous_swarm_e2e \
    --test g50_g54_local_zero_coercion_interop \
    --test g51_g53_server_and_mixed_team_interop \
    --test cli_ux_governance \
    --test cli_exhaustive_oracle
  python3 -I verify/scripts/public-surface-drift-check.py --strict
} 2>&1 | tee "$EVIDENCE_DIR/non-regression.log"

END_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "[G55-G60 7/7] Generating Immutable receipt.json & report.md..."
python3 -I - \
  "$EVIDENCE_DIR" \
  "$IN_DOCKER" \
  "$START_TS" \
  "$END_TS" \
  "$GIT_VER" \
  "$RUST_VER" \
  "$HEAD_SHA" \
  "$DEV_FUSE_AVAILABLE" <<'PY'
import json
import pathlib
import re
import sys

ev_dir = pathlib.Path(sys.argv[1])
in_docker = sys.argv[2] == "true"
start_ts, end_ts, git_ver, rust_ver, head_sha = sys.argv[3:8]
dev_fuse_available = sys.argv[8] == "true"

ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
TEST_RESULT_RE = re.compile(
    r"^test result:\s+(ok|FAILED)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored;"
)


def parse_workspace_version(cargo_toml_path: pathlib.Path) -> str:
    in_ws_pkg = False
    for raw_line in cargo_toml_path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if line.startswith("[") and not line.startswith("[["):
            in_ws_pkg = line == "[workspace.package]"
            continue
        if in_ws_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"', line)
            if m:
                return m.group(1)
    raise SystemExit("FAIL: unable to parse [workspace.package].version from Cargo.toml")


def parse_test_log(log_path: pathlib.Path, label: str) -> dict:
    if not log_path.is_file():
        raise SystemExit(f"FAIL: missing gate log {log_path}")
    text = log_path.read_text(encoding="utf-8", errors="replace")
    passed = 0
    failed = 0
    ignored = 0
    suites = 0
    for raw_line in text.splitlines():
        line = ANSI_RE.sub("", raw_line).strip()
        m = TEST_RESULT_RE.match(line)
        if not m:
            continue
        status_tok, p_cnt, f_cnt, i_cnt = m.group(1), int(m.group(2)), int(m.group(3)), int(m.group(4))
        suites += 1
        passed += p_cnt
        failed += f_cnt
        ignored += i_cnt
        if status_tok != "ok" or f_cnt != 0:
            raise SystemExit(f"FAIL: {label} recorded failing test result in {log_path.name}: {line}")
    if suites == 0 or passed == 0:
        raise SystemExit(
            f"FAIL: {label} parsed unexpected test counts from {log_path.name} "
            f"(suites={suites}, passed={passed})"
        )
    return {
        "passed": passed,
        "failed": failed,
        "ignored": ignored,
        "suites": suites,
    }


def parse_prod_hygiene(path: pathlib.Path) -> dict:
    text = path.read_text(encoding="utf-8")
    vals = {}
    for key in (
        "V2_PROD_FILES_SCANNED",
        "V2_PROD_MISSING_PATHS",
        "V2_PROD_UNWRAP_TODO_HITS",
        "V2_PROD_HANGUL_HITS",
    ):
        m = re.search(rf"^{key}=(\d+)$", text, re.M)
        if not m:
            raise SystemExit(f"FAIL: missing {key} in {path}")
        vals[key] = int(m.group(1))
    if (
        vals["V2_PROD_FILES_SCANNED"] == 0
        or vals["V2_PROD_MISSING_PATHS"] != 0
        or vals["V2_PROD_UNWRAP_TODO_HITS"] != 0
        or vals["V2_PROD_HANGUL_HITS"] != 0
    ):
        raise SystemExit(f"FAIL: prod hygiene audit non-zero violations: {vals}")
    return {
        "status": "PASS",
        "files_scanned": vals["V2_PROD_FILES_SCANNED"],
        "unwrap_todo_hits": vals["V2_PROD_UNWRAP_TODO_HITS"],
        "hangul_hits": vals["V2_PROD_HANGUL_HITS"],
        "log_file": path.name,
    }


workspace_version = parse_workspace_version(pathlib.Path("Cargo.toml"))
if workspace_version != "1.3.0":
    raise SystemExit(
        f"FAIL: Cargo.toml [workspace.package].version must remain frozen at '1.3.0' "
        f"on the ongoing v2.0 R&D branch (found {workspace_version!r}; never bump to 2.0.0 without Level A2 sign-off)"
    )

g40_raw = json.loads((ev_dir / "g40-check.json").read_text(encoding="utf-8"))
if g40_raw.get("status") != "PASS" or g40_raw.get("ip_license_violations", 1) != 0:
    raise SystemExit(f"FAIL: G40 audit did not pass cleanly: {g40_raw}")
g40_cleanroom_ip = {
    "status": g40_raw["status"],
    "packages": g40_raw.get("cargo_metadata", {}).get("total_packages", 0),
    "ws_members": g40_raw.get("cargo_metadata", {}).get("workspace_members", 0),
    "rs_scanned": g40_raw.get("product_sources", {}).get("product_rs_files_scanned", 0),
    "violations": g40_raw.get("ip_license_violations", 0),
    "log_file": "g40-check.json",
}

prod_hygiene = parse_prod_hygiene(ev_dir / "prod-hygiene-audit.txt")

osv_raw = json.loads((ev_dir / "osv-audit.json").read_text(encoding="utf-8"))
osv_mode = osv_raw.get("mode", "live")
osv_status = osv_raw.get("status", "UNKNOWN")
if osv_mode == "live":
    if osv_status != "PASS" or osv_raw.get("vulns_found") != 0 or osv_raw.get("packages_audited", 0) <= 0:
        raise SystemExit(f"FAIL: live OSV.dev audit did not pass cleanly: {osv_raw}")
elif osv_mode == "offline_override":
    if osv_status != "SKIP_OFFLINE":
        raise SystemExit(f"FAIL: unexpected offline OSV audit state: {osv_raw}")
else:
    raise SystemExit(f"FAIL: unrecognized OSV audit mode: {osv_raw}")

osv_audit = {
    "status": osv_status,
    "mode": osv_mode,
    "packages_audited": osv_raw.get("packages_audited", 0),
    "vulns_found": osv_raw.get("vulns_found"),
    "log_file": "osv-audit.json",
}
if "packages_in_lockfile" in osv_raw:
    osv_audit["packages_in_lockfile"] = osv_raw["packages_in_lockfile"]
if "error" in osv_raw:
    osv_audit["error"] = osv_raw["error"]

gate_specs = [
    ("G55", "g55-durability.log", "Storage durability, crash-consistency & pin/epoch-safe K-Journal GC"),
    ("G56", "g56-dirstate.log", "DirstateV2 racy-git elimination, full stat identity & special entries"),
    ("G57", "g57-kmerge.log", "K-Merge algebraic completeness, rename/copy detection & 10k property fuzz"),
    ("G58", "g58-kdag-revset.log", "K-DAG & arks-revset differential equivalence, 0-FN Bloom & 100k scale"),
    ("G59", "g59-vfs.log", "arks-vfs complete POSIX FUSE v7 protocol, dynamic OS watchers & --features vfs build"),
    ("G60", "g60-chaos-oracle.log", "Long-horizon mixed Git <-> Kinetic <-> Notes <-> Serve state-machine chaos oracle"),
]

gates = {}
g55_g60_passed = 0
for gate_id, log_name, scope in gate_specs:
    stats = parse_test_log(ev_dir / log_name, gate_id)
    g55_g60_passed += stats["passed"]
    gates[gate_id] = {
        "status": "PASS",
        "scope": scope,
        "tests_passed": stats["passed"],
        "tests_failed": stats["failed"],
        "tests_ignored": stats["ignored"],
        "log_file": log_name,
    }

non_reg_log = ev_dir / "non-regression.log"
non_reg_stats = parse_test_log(non_reg_log, "non-regression")
non_reg_text = non_reg_log.read_text(encoding="utf-8", errors="replace")
if "Public Surface Drift Audit" not in non_reg_text or "**PASS**" not in non_reg_text:
    raise SystemExit("FAIL: non-regression.log missing strict Public Surface Drift Audit PASS verdict")

non_regression = {
    "status": "PASS",
    "v1_x_and_v2_0_tests_passed": non_reg_stats["passed"],
    "v1_regressions": 0,
    "public_surface_drift_strict": "PASS",
    "log_file": "non-regression.log",
}

honesty_notes = [
    "Ongoing non-release R&D verification track on dedicated integration branch v2.0 (release_scheduled: false); passing G55-G60 certifies Kinetic engine completeness and integrity but does not authorize release promotion, tagging, or registry publishing.",
    "main and v1.0 remain strictly untouched; Cargo.toml workspace version remains frozen at 1.3.0 pending explicit Level A2 owner promotion and release sign-off.",
    f"Host-gated /dev/fuse kernel mount boundary observed honestly (dev_fuse_kernel_mount_available: {'true' if dev_fuse_available else 'false'}); pure-Rust 19-opcode POSIX FUSE v7 frame dispatch, VirtualTreeFs projection, dynamic OS watcher stress, and optional --features vfs workspace compilation verified cleanly while live kernel FUSE mounts remain host-privileged.",
]
if not in_docker:
    honesty_notes.append(
        "Advisory host execution (in_docker: false): authoritative clean-room certification requires execution inside Docker image arks-verify-m1:0.1.0 (git version 2.39.5)."
    )
if osv_mode != "live":
    honesty_notes.append(
        "OSV.dev live CVE query was bypassed via ARKS_ALLOW_OFFLINE_OSV=1 override (status: SKIP_OFFLINE); re-run online before treating this receipt as a complete security certification."
    )

receipt = {
    "gate": "G55-G60",
    "program": "arks v2.0 Kinetic Engine Completeness & Integrity R&D Verification",
    "status": "PASS",
    "in_docker": in_docker,
    "started_at": start_ts,
    "finished_at": end_ts,
    "git_version": git_ver,
    "rustc_version": rust_ver,
    "head_sha": head_sha,
    "workspace_version": workspace_version,
    "release_scheduled": False,
    "gates": gates,
    "g40_cleanroom_ip": g40_cleanroom_ip,
    "prod_hygiene": prod_hygiene,
    "osv_audit": osv_audit,
    "non_regression": non_regression,
    "totals": {
        "g55_g60_tests_passed": g55_g60_passed,
        "non_regression_tests_passed": non_reg_stats["passed"],
        "total_cleanroom_tests_passed": g55_g60_passed + non_reg_stats["passed"],
        "total_failed": 0,
    },
    "dev_fuse_kernel_mount_available": dev_fuse_available,
    "honesty_notes": honesty_notes,
}

(ev_dir / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")

osv_summary = (
    f"`{osv_audit['packages_audited']}` crates audited, `{osv_audit['vulns_found']}` CVEs (`mode={osv_mode}`)"
    if osv_mode == "live"
    else f"`SKIP_OFFLINE` (`{osv_audit.get('packages_in_lockfile', 0)}` lockfile crates; `ARKS_ALLOW_OFFLINE_OSV=1`)"
)
total_tests = g55_g60_passed + non_reg_stats["passed"]

report_lines = [
    "# `arks v2.0` Kinetic Engine Completeness & Integrity R&D Verification Report (`G55-G60`)",
    "",
    f"- **Program:** `{receipt['program']}`",
    f"- **Branch / Commit:** `v2.0` @ `{head_sha}` (`main` and `v1.0` strictly untouched)",
    f"- **Workspace Version (`Cargo.toml`):** `{workspace_version}` (frozen; `release_scheduled: false`)",
    f"- **Venue:** `in_docker={str(in_docker).lower()}` (`{git_ver}`, `{rust_ver}`)",
    f"- **Window (UTC):** `{start_ts}` -> `{end_ts}`",
    f"- **`/dev/fuse` Kernel Mount Available:** `{str(dev_fuse_available).lower()}`",
    f"- **Verdict:** **PASS** (`{total_tests}` total tests passed: `{g55_g60_passed}` across `G55-G60` + `{non_reg_stats['passed']}` non-regression, `0` failed, `0` `v1.x` regressions)",
    "",
    "## 1. Verification Matrix Summary",
    "",
    "| Gate / Audit | Scope | Observed Result | Log Artifact | Verdict |",
    "|---|---|---|---|---|",
    f"| **G40** | Clean-room IP, `Apache-2.0 OR MIT`, 0 GPL/`gix`/CELIR/spawns | `{g40_cleanroom_ip['packages']}` pkgs, `{g40_cleanroom_ip['ws_members']}` ws members, `{g40_cleanroom_ip['rs_scanned']}` Rust files, `{g40_cleanroom_ip['violations']}` violations | `{g40_cleanroom_ip['log_file']}` | **{g40_cleanroom_ip['status']}** |",
    f"| **Prod Hygiene** | Zero `.unwrap()`/`.expect()`/`todo!()`/`unimplemented!()`/`NotImplemented`/Hangul across `v2.0` product code | `{prod_hygiene['files_scanned']}` files scanned, `{prod_hygiene['unwrap_todo_hits']}` unwrap/stub hits, `{prod_hygiene['hangul_hits']}` Hangul hits | `{prod_hygiene['log_file']}` | **PASS** |",
    f"| **OSV.dev** | `Cargo.lock` crates.io RustSec / CVE audit | {osv_summary} | `{osv_audit['log_file']}` | **{osv_audit['status']}** |",
]

for gate_id, log_name, scope in gate_specs:
    g = gates[gate_id]
    report_lines.append(
        f"| **{gate_id}** | {scope} | `{g['tests_passed']}` passed, `{g['tests_failed']}` failed, `{g['tests_ignored']}` ignored | `{log_name}` | **{g['status']}** |"
    )

report_lines.extend([
    f"| **Non-Regression** | `v1.x` & `v2.0` (`G41-G48`, `G50-G54`, CLI UX & exhaustive oracle) + `public-surface-drift-check.py --strict` | `{non_regression['v1_x_and_v2_0_tests_passed']}` passed, `{non_regression['v1_regressions']}` `v1.x` regressions, drift `PASS` | `{non_regression['log_file']}` | **{non_regression['status']}** |",
    "",
    "## 2. Honesty Notes",
    "",
])
for note in honesty_notes:
    report_lines.append(f"- {note}")
report_lines.append("")

(ev_dir / "report.md").write_text("\n".join(report_lines), encoding="utf-8")
PY

echo "[G55-G60] PASS — receipts written to $EVIDENCE_DIR/receipt.json and $EVIDENCE_DIR/report.md"
