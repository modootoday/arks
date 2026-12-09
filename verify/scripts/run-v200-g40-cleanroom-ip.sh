#!/usr/bin/env bash
set -euo pipefail

# Authoritative Docker Clean-Room verification for arks v2.0 Gate G40:
# - Clean-room IP & SPDX license lock (Apache-2.0 OR MIT workspace, permissive-only Cargo.lock)
# - Zero gix, zero CELIR, zero GPL/LGPL/AGPL, zero jj/sapling provenance headers
# - Zero product-path git/gh/jj/sl/python/node subprocess spawns
# - Specfold v2.0 link & English-only integrity

export PATH="/usr/local/cargo/bin:$PATH"
RECEIPT_OUT="${ARKS_RECEIPT_OUT:-}"

IN_DOCKER=false
if [ -f /.dockerenv ] || grep -qa docker /proc/1/cgroup 2>/dev/null; then
  IN_DOCKER=true
fi

STOCK_GIT_VERSION="$(git --version)"

TMP_JSON="$(mktemp)"
trap 'rm -f "$TMP_JSON"' EXIT

python3 verify/scripts/check-v2-cleanroom-license.py --repo-root . --receipt-out "$TMP_JSON"

# Validate v2.0 Specfold links & zero Hangul
python3 - <<'PY'
import importlib.util, pathlib, sys
spec = importlib.util.spec_from_file_location("gov", "verify/scripts/agy-governance-check.py")
gov = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gov)
files = [
    ".spec/research/20261129153000-arks-jj-sapling-comparative-clean-room.research.md",
    ".spec/adr/20261129153000-arks-v2-clean-room-kinetic-architecture.adr.md",
    ".spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md",
    ".spec/plan/20261129153000-arks-v2-nextgen-roadmap.plan.md",
    ".spec/plan/20261129160000-arks-v2-zero-convergence-implementation.plan.md",
]
errors = []
for f in files:
    text = pathlib.Path(f).read_text(encoding="utf-8")
    if gov.HANGUL_RE.search(text):
        errors.append(f"Hangul in {f}")
    if gov.HOME_PATH_RE.search(text):
        errors.append(f"Home path in {f}")
gov.check_specfold_links(files, errors)
if errors:
    print("FAIL:", errors, file=sys.stderr)
    sys.exit(1)
print("PASS: v2.0 Specfold integrity green (5 docs)")
PY

if [ -n "$RECEIPT_OUT" ]; then
  mkdir -p "$(dirname "$RECEIPT_OUT")"
  python3 - "$TMP_JSON" "$RECEIPT_OUT" "$IN_DOCKER" "$STOCK_GIT_VERSION" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
data["in_docker"] = sys.argv[3] == "true"
data["stock_git_version"] = sys.argv[4]
data["specfold_v2_integrity"] = "PASS"
pathlib.Path(sys.argv[2]).write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
PY
  echo "Receipt written to $RECEIPT_OUT"
fi

echo "arks v2.0 G40 clean-room IP & license gate: PASS"
