---
type: plan
title: "v1.7.0 CLI Exhaustive Compatibility & 1:1 Stock-Git Oracle Execution Plan (X1-X6)"
status: archived
sot: v1-7-0-cli-global-opts-symlink-porcelain-unborn-and-oracle
created: 2026-11-29
updated: 2026-11-29
---

# v1.7.0 CLI Exhaustive Compatibility Execution Plan (X1-X6)

## Waves

1. **Wave 0 (`agy/gov/v170-cli-exhaustive-oracle-spec`):**
   - Land SoT `v1-7-0-cli-global-opts-symlink-porcelain-unborn-and-oracle.sot.md` and this plan.
   - Verify `public-surface-drift-check.py` (0 errors, 0 warnings) and merge via 3-OS CI.

2. **Wave 1 (`agy/cli/v170-x1-x6-global-opts-symlink-oracle`):**
   - **X1 (`crates/arks/src/cmd/core.rs`):** Symlink-faithful `cmd_add` + `stage_blob_entry` using `symlink_metadata` + `read_link` (`0o120000`).
   - **X2 (`crates/arks/src/factory/overlap.rs`):** Route `--porcelain`, `--porcelain=*`, `--short`, `-s`, `-z` to `PeerMode::GitOnly`.
   - **X3 (`crates/arks/src/factory/registry.rs`, `crates/arks/src/util.rs`):** Implement full `git(1) §OPTIONS` global options and `GIT_DIR`/`GIT_WORK_TREE` support in `open_repo()`/`work_tree()`.
   - **X4 (`crates/arks/src/cmd/branch.rs`, `crates/arks/src/cmd/log_cmd.rs`):** Unborn HEAD `checkout -b` / `switch -c` (`rc=0`) and `log` (`rc=128`).
   - **X5 (`crates/arks/src/factory/registry.rs`):** Universal subcommand `--help`/`-h` (preserving `grep -h`) and `arks help <cmd>` / `arks help -a`.
   - **X6 (`crates/arks/tests/cli_exhaustive_oracle.rs`):** Comprehensive 1:1 stock-Git oracle test suite covering X1–X5 + 25+ previously uncovered plumbing/porcelain commands, pipes/stdin, subdirs, symlinks, conflicts, and 3-personality dispatch.
   - Pass `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, all tests, and 3-OS CI, then merge to `main`.

3. **Wave 2 (`agy/verify/v170-x6-cli-oracle-cleanroom-receipt`):**
   - Add and run `verify/scripts/run-v170-cli-exhaustive-oracle-cleanroom.sh` inside Docker `arks-verify-m1:0.1.0`.
   - Land `.spec/evidence/20261129075000-v1-7-0-cli-exhaustive-oracle/receipt.json`, wire into `.github/workflows/nightly-cleanroom.yml`, promote SoT to `Verified (Docker)`, update `docs/completion.md`, merge via 3-OS CI, and confirm live Nightly CI GREEN with `annotations: []`.
