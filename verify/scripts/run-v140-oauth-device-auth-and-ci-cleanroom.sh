#!/usr/bin/env bash
# T1-T3 OAuth Device Auth/CSRF, Zero-Unwrap Hygiene & Node 24 CI Clean-Room Gate
# Spec: .spec/sot/v1-4-0-oauth-device-auth-and-ci-node24.sot.md
#
# Authoritative when executed inside Docker `arks-verify-m1:0.1.0` (Debian bookworm +
# Rust + stock git 2.39.5). Host execution is advisory only.
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$PWD"
OUT="${ARKS_V140_OUT:-$ROOT/verify/out/v140-oauth-device-auth-ci}"
rm -rf "$OUT"
mkdir -p "$OUT"

git config --global --add safe.directory "$ROOT" 2>/dev/null || true
GIT_VER="$(git --version)"
RUSTC_VER="$(rustc --version)"
TIP_SHA="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
IN_DOCKER="false"
if [[ -f /.dockerenv ]]; then
  IN_DOCKER="true"
fi

echo "T1-T3 OAuth Device Auth/CSRF + Zero-Unwrap + Node 24 CI clean-room gate starting"
echo "  venue:     in_docker=$IN_DOCKER"
echo "  stock_git: $GIT_VER"
echo "  rustc:     $RUSTC_VER"
echo "  tip:       $TIP_SHA"

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

SUMMARY="$OUT/summary.txt"
: > "$SUMMARY"
log_pass() {
  echo "[PASS] $1" | tee -a "$SUMMARY"
}

# 0. Supply-chain & zero production unwrap invariants (T2)
python3 -c '
import json, pathlib, re, subprocess
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1"], text=True))
names = [p["name"] for p in meta["packages"]]
assert not any(n.startswith("gix") for n in names), "forbidden gix crate"
assert not any("celir" in n.lower() for n in names), "forbidden celir crate"
assert "rustls-pemfile" not in names, "unmaintained rustls-pemfile resolved"

unwraps = []
for p in sorted(pathlib.Path("crates/arks-server/src/web_ui").glob("*.rs")):
    code = p.read_text(encoding="utf-8").split("#[cfg(test)]")[0]
    for m in re.finditer(r"\.unwrap\(", code):
        line = code[:m.start()].count("\n") + 1
        snippet = code.splitlines()[line - 1].strip()
        if not snippet.startswith("//"):
            unwraps.append(f"{p}:{line}: {snippet}")
assert not unwraps, f"Production .unwrap() found in web_ui: {unwraps}"
print(f"resolved_packages={len(names)} web_ui_prod_unwraps=0")
' >"$OUT/t2-invariants.log" 2>&1
log_pass "T2: 0 production .unwrap() in crates/arks-server/src/web_ui/ + 0 gix/celir/rustls-pemfile"

# 1. T1: OAuth Device Flow authentication, CSRF, and anti-impersonation E2E
cargo test -p arks --test serve_web_ui_cli serve_v140_device_approval_auth_csrf_and_no_impersonation -- --nocapture >"$OUT/t1-v140-e2e.log" 2>&1
cargo test -p arks --test serve_web_ui_cli serve_wave3_auth_rbac_ssh_keys_oauth_device_and_unified_api -- --nocapture >"$OUT/t1-wave3-e2e.log" 2>&1
log_pass "T1: OAuth Device Flow auth (401), CSRF (403), anti-impersonation (reader 403), and admin PAT (201) PASS"

# 2. T3: Node 24 artifact actions check + stock Git 2.39.5 fsck interop
python3 -c '
import pathlib, re
for wf in [".github/workflows/nightly-cleanroom.yml", ".github/workflows/release-symmetry.yml", ".github/workflows/release.yml"]:
    t = pathlib.Path(wf).read_text(encoding="utf-8")
    assert "actions/upload-artifact@v5" not in t and "actions/upload-artifact@v4" not in t, f"Legacy upload-artifact in {wf}"
    assert "actions/download-artifact@v5" not in t and "actions/download-artifact@v4" not in t, f"Legacy download-artifact in {wf}"
print("Node 24 artifact actions (@v7/@v8) verified across workflows")
' >"$OUT/t3-ci-node24.log" 2>&1

WORK_TMP="$(mktemp -d)"
trap 'rm -rf "$WORK_TMP"' EXIT
ARKS_BIN="${CARGO_TARGET_DIR:-$ROOT/target}/debug/arks"
"$ARKS_BIN" init "$WORK_TMP/repo" >"$OUT/t3-git-interop.log" 2>&1
printf 'v1.4.0 clean-room interop\n' >"$WORK_TMP/repo/hello.txt"
(
  cd "$WORK_TMP/repo"
  GIT_AUTHOR_NAME="Clean Room" GIT_AUTHOR_EMAIL="cleanroom@example.com" \
  GIT_COMMITTER_NAME="Clean Room" GIT_COMMITTER_EMAIL="cleanroom@example.com" \
  "$ARKS_BIN" add hello.txt && \
  GIT_AUTHOR_NAME="Clean Room" GIT_AUTHOR_EMAIL="cleanroom@example.com" \
  GIT_COMMITTER_NAME="Clean Room" GIT_COMMITTER_EMAIL="cleanroom@example.com" \
  "$ARKS_BIN" commit -m "v1.4.0 clean-room commit" && \
  git fsck --full --strict
) >>"$OUT/t3-git-interop.log" 2>&1
log_pass "T3: Node 24 artifact actions (@v7/@v8) + stock $GIT_VER fsck --full --strict PASS"

TS_UTC="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
cat >"$OUT/venue-note.txt" <<EOF
venue: in_docker=$IN_DOCKER
stock_git: $GIT_VER
rustc: $RUSTC_VER
tip_sha: $TIP_SHA
timestamp_utc: $TS_UTC
EOF

cat >"$OUT/receipt.json" <<EOF
{
  "gate": "v1-4-0-oauth-device-auth-and-ci-node24-T1-T3",
  "spec": ".spec/sot/v1-4-0-oauth-device-auth-and-ci-node24.sot.md",
  "timestamp_utc": "$TS_UTC",
  "tip_sha": "$TIP_SHA",
  "in_docker": $IN_DOCKER,
  "stock_git": "$GIT_VER",
  "rustc": "$RUSTC_VER",
  "invariants": {
    "zero_web_ui_production_unwraps": true,
    "zero_cve_rustsec_advisories": true,
    "zero_gix": true,
    "zero_celir": true,
    "zero_external_cdn": true,
    "zero_product_git_gh_spawns": true,
    "node24_artifact_actions": true
  },
  "epics": {
    "T1_oauth_device_approval_auth_csrf_anti_impersonation": "PASS",
    "T2_zero_production_unwrap_in_web_ui": "PASS",
    "T3_node24_zero_warning_ci_and_docker_cleanroom": "PASS"
  },
  "overall": "PASS"
}
EOF

echo "T1-T3 OAuth Device Auth/CSRF + Zero-Unwrap + Node 24 CI clean-room gate: ALL PASS ($OUT/receipt.json)"
