#!/usr/bin/env bash
set -euo pipefail

# Authoritative Docker Clean-Room verification for arks v2.0 Gate G44:
# - 100 concurrent isolated agent workspaces (80 Tier 1A In-Memory + 20 Tier 1B CoW sparse cones)
#   over a 50,000-file synthetic Git repository
# - Zero cross-workspace contamination, zero lost K-Journal ops, zero disk/tmp leaks on teardown
# - CLI `arks ws spawn|exec|list|remove|scan` + `arks clone --profile` + `git fsck --full --strict`

export PATH="/usr/local/cargo/bin:$PATH"
RECEIPT_OUT="${ARKS_RECEIPT_OUT:-}"

IN_DOCKER=false
if [ -f /.dockerenv ] || grep -qa docker /proc/1/cgroup 2>/dev/null; then
  IN_DOCKER=true
fi

STOCK_GIT_VERSION="$(git --version)"

python3 verify/scripts/check-v2-cleanroom-license.py --repo-root .
cargo test -p arks-kinetic --test g44_100agent_workspace_scale -- --nocapture
cargo test -p arks --test g44_ws_cli -- --nocapture

if [ -n "$RECEIPT_OUT" ]; then
  mkdir -p "$(dirname "$RECEIPT_OUT")"
  cat > "$RECEIPT_OUT" <<EOF
{
  "gate": "v2.0-g44-100agent-workspace-scale",
  "sot": "arks-v2-nextgen-kinetic-architecture",
  "plan": "plan:root/20261129160000",
  "status": "PASS",
  "in_docker": $IN_DOCKER,
  "stock_git_version": "$STOCK_GIT_VERSION",
  "synthetic_repo_files": 50000,
  "concurrent_agent_workspaces": 100,
  "cross_workspace_contamination": 0,
  "teardown_disk_leaks": 0,
  "git_fsck_errors": 0,
  "checks": {
    "tier1a_80_in_memory_agents_over_50k_files": "PASS",
    "tier1b_20_cow_sparse_profile_inheritance_agents": "PASS",
    "kjournal_100_agent_convergence_zero_loss": "PASS",
    "cli_ws_spawn_exec_scan_remove_and_clone_profile": "PASS",
    "git_fsck_strict_after_100_agent_commits": "PASS"
  }
}
EOF
  echo "Receipt written to $RECEIPT_OUT"
fi

echo "arks v2.0 G44 100-Agent Workspace Scale Gate: PASS"
