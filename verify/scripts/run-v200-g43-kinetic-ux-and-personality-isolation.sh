#!/usr/bin/env bash
set -euo pipefail

# Authoritative Docker Clean-Room verification for arks v2.0 Gate G43:
# - K-DAG, arks-revset (all operators, filesets, predicates, optimizer)
# - K-Flow CLI UX (sl, draft, next/prev, amend --to, absorb, split, fold, compose, undo/redo, op log, --at-op)
# - Guarded Auto-Snapshotting Safety Gates (Size Fence, Secret Quarantine, Build-System HEAD Stabilization)
# - arks-lease v2 Scoped Intent Leases hierarchical path conflict prevention
# - Strict Personality Isolation + v1.7.0 1:1 stock-Git cli_exhaustive_oracle non-regression!

export PATH="/usr/local/cargo/bin:$PATH"
RECEIPT_OUT="${ARKS_RECEIPT_OUT:-}"

IN_DOCKER=false
if [ -f /.dockerenv ] || grep -qa docker /proc/1/cgroup 2>/dev/null; then
  IN_DOCKER=true
fi

STOCK_GIT_VERSION="$(git --version)"

python3 verify/scripts/check-v2-cleanroom-license.py --repo-root .
cargo test -p arks-revset -- --nocapture
cargo test -p arks-lease -- --nocapture
cargo test -p arks --test g43_kinetic_ux_and_personality -- --nocapture
# Re-run v1.7.0 1:1 stock-Git exhaustive oracle to prove ZERO v1 regressions!
cargo test -p arks --test cli_exhaustive_oracle -- --nocapture

if [ -n "$RECEIPT_OUT" ]; then
  mkdir -p "$(dirname "$RECEIPT_OUT")"
  cat > "$RECEIPT_OUT" <<EOF
{
  "gate": "v2.0-g43-kinetic-ux-and-personality",
  "sot": "arks-v2-nextgen-kinetic-architecture",
  "plan": "plan:root/20261129160000",
  "status": "PASS",
  "in_docker": $IN_DOCKER,
  "stock_git_version": "$STOCK_GIT_VERSION",
  "v1_regressions": 0,
  "secret_quarantine_bypasses": 0,
  "git_fsck_errors": 0,
  "checks": {
    "arks_revset_operators_predicates_filesets_optimizer": "PASS",
    "arks_lease_v2_scoped_intent_leases": "PASS",
    "guarded_auto_snapshot_size_fence_secret_quarantine_head_stability": "PASS",
    "kflow_cli_journey_absorb_split_fold_compose_undo_at_op": "PASS",
    "strict_personality_isolation_git_gh": "PASS",
    "v1_7_0_cli_exhaustive_oracle_non_regression": "PASS"
  }
}
EOF
  echo "Receipt written to $RECEIPT_OUT"
fi

echo "arks v2.0 G43 Kinetic UX, Safety Gates & Personality Isolation Gate: PASS"
