#!/usr/bin/env bash
set -euo pipefail

# Authoritative Docker Clean-Room verification for arks v2.0 Gate G45:
# - 100,000-commit synthetic K-DAG build, linear-segment compression & 20,000 O(1) ancestry queries
# - Tier 3 Merkle dirstate-v2 O(changed) incremental scan over 2,500 files
# - Tier 2 optional `arks-vfs` (`--features vfs`): VirtualTreeFs lazy projection, FUSE v7 ABI
#   wire framing, OS CoW reflink helper, Linux inotify watcher, and honest /dev/fuse probe

export PATH="/usr/local/cargo/bin:$PATH"
RECEIPT_OUT="${ARKS_RECEIPT_OUT:-}"

IN_DOCKER=false
if [ -f /.dockerenv ] || grep -qa docker /proc/1/cgroup 2>/dev/null; then
  IN_DOCKER=true
fi

DEV_FUSE_AVAILABLE=false
if [ -c /dev/fuse ] && [ -r /dev/fuse ] && [ -w /dev/fuse ]; then
  DEV_FUSE_AVAILABLE=true
fi

STOCK_GIT_VERSION="$(git --version)"

python3 verify/scripts/check-v2-cleanroom-license.py --repo-root .
cargo test -p arks-kinetic --test g45_monorepo_kdag_scale -- --nocapture
cargo test -p arks-vfs -- --nocapture
# Verify optional `--features vfs` builds cleanly on the sole `arks` binary (OD-3)!
cargo check -p arks --features vfs

if [ -n "$RECEIPT_OUT" ]; then
  mkdir -p "$(dirname "$RECEIPT_OUT")"
  cat > "$RECEIPT_OUT" <<EOF
{
  "gate": "v2.0-g45-monorepo-kdag-scale",
  "sot": "arks-v2-nextgen-kinetic-architecture",
  "plan": "plan:root/20261129160000",
  "status": "PASS",
  "in_docker": $IN_DOCKER,
  "stock_git_version": "$STOCK_GIT_VERSION",
  "kdag_commits": 100000,
  "kdag_ancestry_queries": 20000,
  "dev_fuse_kernel_mount_available": $DEV_FUSE_AVAILABLE,
  "checks": {
    "kdag_100k_commit_o1_ancestry_and_segments": "PASS",
    "dirstate_v2_merkle_o_changed_incremental_scan": "PASS",
    "arks_vfs_virtual_tree_fs_and_fuse_v7_wire_codec": "PASS",
    "arks_vfs_cow_reflink_and_inotify_watcher": "PASS",
    "arks_cli_optional_vfs_feature_build": "PASS"
  }
}
EOF
  echo "Receipt written to $RECEIPT_OUT"
fi

echo "arks v2.0 G45 Monorepo K-DAG, Merkle dirstate-v2 & VFS Projection Gate: PASS"
