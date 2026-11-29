#!/usr/bin/env bash
set -euo pipefail

# Authoritative Docker Clean-Room verification for v1.7.0 CLI Exhaustive Compatibility (X1-X6):
# - X1: Symlink-faithful staging (0o120000, read_link, broken symlinks) vs stock git 2.39.5
# - X2: Porcelain/short status banner purity & porcelain v2 unmerged (`u`) records
# - X3: Full git(1) global options & GIT_DIR / GIT_WORK_TREE wiring
# - X4: Unborn HEAD checkout -b / switch -c / log exit 128 parity
# - X5: Subcommand --help / -h (preserving grep -h & show-ref -h) and help <cmd>
# - X6: Subdir/spaces, merge-conflict state machine, and 25+ plumbing/pipe/stdin oracle matrix

export PATH="/usr/local/cargo/bin:$PATH"
RECEIPT_OUT="${ARKS_RECEIPT_OUT:-}"

IN_DOCKER=false
if [ -f /.dockerenv ] || grep -qa docker /proc/1/cgroup 2>/dev/null; then
  IN_DOCKER=true
fi

STOCK_GIT_VERSION="$(git --version)"

ZERO_GIX=true
if grep -qE '^name = "gix' Cargo.lock; then
  ZERO_GIX=false
fi
ZERO_CELIR=true
if grep -qi 'celir' Cargo.lock; then
  ZERO_CELIR=false
fi
ZERO_EXTERNAL_CDN=true
if grep -rnE 'https?://(cdn\.|unpkg\.com|cdnjs\.|fonts\.googleapis\.com)' crates/arks-server/src/web_ui/ >/dev/null 2>&1; then
  ZERO_EXTERNAL_CDN=false
fi

if [ "$ZERO_GIX" != "true" ] || [ "$ZERO_CELIR" != "true" ] || [ "$ZERO_EXTERNAL_CDN" != "true" ]; then
  echo "FAIL: supply-chain/CDN invariant violated (gix=$ZERO_GIX celir=$ZERO_CELIR cdn=$ZERO_EXTERNAL_CDN)" >&2
  exit 1
fi

# Run all 7 exhaustive 1:1 stock-Git oracle suites inside clean-room container
cargo test -p arks --test cli_exhaustive_oracle -- --nocapture

if [ -n "$RECEIPT_OUT" ]; then
  mkdir -p "$(dirname "$RECEIPT_OUT")"
  cat > "$RECEIPT_OUT" <<EOF
{
  "gate": "v1.7.0-cli-exhaustive-oracle",
  "sot": "v1-7-0-cli-global-opts-symlink-porcelain-unborn-and-oracle",
  "status": "PASS",
  "in_docker": $IN_DOCKER,
  "stock_git_version": "$STOCK_GIT_VERSION",
  "zero_gix": $ZERO_GIX,
  "zero_celir": $ZERO_CELIR,
  "zero_external_cdn": $ZERO_EXTERNAL_CDN,
  "checks": {
    "x1_symlink_staging_120000_vs_stock_git": "PASS",
    "x2_porcelain_short_purity_and_v2_unmerged_u": "PASS",
    "x3_global_git_options_and_git_dir_work_tree": "PASS",
    "x4_unborn_head_checkout_b_switch_c_and_log_128": "PASS",
    "x5_subcommand_help_and_help_cmd_consistency": "PASS",
    "x6_merge_conflict_subdir_and_plumbing_stdin_oracle": "PASS"
  }
}
EOF
  echo "Receipt written to $RECEIPT_OUT"
fi

echo "v1.7.0 CLI Exhaustive Compatibility (X1-X6) clean-room gate: PASS"
