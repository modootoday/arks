# v1.0 Dogfooding Cycle 2 (Pack A: R8-R9) — Before vs After Convergence Report

- **Branch:** `v1.0` (`1.x` GA LTS, feature-frozen, 18 workspace crates, zero `v2.0` Kinetic infrastructure)
- **Plan:** `plan:root/20261201120500` (`.spec/plan/20261201120500-v1-dogfood-cycle-2-pack-a.plan.md`)
- **Baseline evidence:** `.spec/evidence/20261201121700-v1-dogfood-cycle-2-baseline/` (`v1.3.2` @ `e19c2ab5`)
- **Convergence evidence:** `.spec/evidence/20261201124700-v1-dogfood-cycle-2-convergence/` (`v1.0` @ `bd73c114`, post-PR #389 & PR #395)

## Executive Summary (Authoritative Docker Clean-Room & Host Advisory)

| Metric | Baseline (Docker, `e19c2ab5`) | Convergence (Docker, `bd73c114`) | Baseline (Host, `e19c2ab5`) | Convergence (Host, `bd73c114`) |
|--------|-------------------------------|----------------------------------|-----------------------------|--------------------------------|
| Venue authority | **Authoritative** (`arks-stress:local`, `git 2.43.0`) | **Authoritative** (`arks-stress:local`, `git 2.43.0`) | Advisory (`git 2.56.1` + live `api.github.com`) | Advisory (`git 2.56.1` + live `api.github.com`) |
| Total checks passed | `116 / 121` | **`120 / 121`** | `117 / 122` | **`121 / 122`** |
| Commands executed | `166` (`fallback_used=0`) | `166` (`fallback_used=0`) | `167` (`fallback_used=0`) | `167` (`fallback_used=0`) |
| `git fsck --full --strict` failures | `0 / 7` | **`0 / 7`** | `0 / 7` | **`0 / 7`** |
| `P0` / `P1` / `P2` / `P3` friction | `0 / 4 / 0 / 1` | **`0 / 0 / 0 / 1`** | `0 / 4 / 0 / 1` | **`0 / 0 / 0 / 1`** |
| `R1`–`R5`, `R7`, `R8` suites | 100% PASS (`91/91`) | **100% PASS (`91/91`)** | 100% PASS (`92/92`) | **100% PASS (`92/92`)** |
| `R9` (Pack A: bisect/bundle/archive/notes/follow/diff/clean) | `13 / 17` (`4 P1`) | **`17 / 17` (`0 P1`)** | `13 / 17` (`4 P1`) | **`17 / 17` (`0 P1`)** |
| `R6` (lease/doctor/shim) | `12 / 13` (`1 P3`) | `12 / 13` (`1 P3`, G18-compat bare `lease inspect`) | `12 / 13` (`1 P3`) | `12 / 13` (`1 P3`, G18-compat bare `lease inspect`) |

## Resolved Findings & Root-Cause PRs (`port/all-active`)

| Finding / Observation | Severity | Root Cause | Fix PR | Verification |
|-----------------------|----------|------------|--------|--------------|
| `F-R9-002..004`: `arks bundle create` crashed on shallow clones (`object not found`) cascading into `bundle verify` & `bundle unbundle` | **P1** | `crates/arks/src/cmd/bundle.rs` walked commit parents in `reachable()` and prerequisite collection without checking `repo.is_shallow_commit()` | PR #395 (`bd73c114`, `port/all-active`) | `R9 17/17` PASS (Docker & Host, including stock `git bundle verify` oracle & `git fsck --full --strict`), plus `bundle_create_verify_unbundle_on_shallow_repository` |
| `F-R9-005`: `arks log --follow --oneline -- <renamed-file>` stopped at rename commit and omitted pre-rename history | **P1** | `crates/arks/src/cmd/log_cmd.rs` treated `--follow` as a static pathspec filter instead of propagating renames | PR #395 (`bd73c114`, `port/all-active`) | `R9 17/17` PASS (exact 1:1 stock Git oracle match), plus `log_follow_tracks_exact_and_inexact_renames_across_history` |
| Racy-git same-size same-tick overwrite missed by `status`, `diff`, and `commit -am` (observed during `cli_exhaustive_oracle`) | **P1 (hardening)** | `index_stat_matches()` and `stat_clean()` skipped content verification even when `entry.mtime >= index_mtime` (per `git-scm.com/docs/racy-git`) | PR #395 (`bd73c114`, `port/all-active`) | `racy_git_same_size_rapid_overwrite_detected_by_status_diff_and_commit_a` (12/12 rapid overwrites) + `cli_exhaustive_oracle` 7/7 PASS |
| Windows NTFS 32-thread `arks-lease` lock contention timeout on `v1.0` CI (`durable_lease_32_threads_concurrent_save_no_corruption_or_tmp_leak`) | **CI stability** | `LOCK_TIMEOUT` was 5s in `crates/arks-lease/src/durable.rs` (insufficient for 256 serial `FlushFileBuffers` cycles under 15.6ms Windows timer granularity) and `Drop` lacked `PermissionDenied` retry | PR #389 (`d19394f1`, `port/all-active`) | 13/13 CI GREEN including `windows-2025`, `macos-15`, `ubuntu-24.04`, `msrv (1.88)`, plus `remove_file_with_retry_is_idempotent_and_timeout_covers_bursts` |

## Accepted Residual

- `F-R6-001` (`P3`, intentional): bare `arks lease inspect` retains G18 concurrency-gate catalog notes asserted by `verify/gates/g018-concurrency-issue-compare/tests/issue_compare.rs`, while `arks lease list`, `arks lease inspect <id>`, and `arks lease inspect --json` remain concise and jargon-free.

## R7 Real-Repository Performance Non-Regression (Docker Authoritative, 3-Repeat Median)

| Workload | Baseline `arks` (ms) | Convergence `arks` (ms) | Convergence stock `git` (ms) | Convergence Ratio |
|----------|----------------------|-------------------------|------------------------------|-------------------|
| `status --porcelain` | 28.60 | 27.71 | 37.22 | **0.74x** |
| `diff HEAD~5..HEAD --stat` | 23.26 | 22.12 | 13.70 | 1.61x |
| `log -n 50 --oneline` | 7.11 | 7.05 | 4.92 | 1.43x |
| `grep -n RefUpdateGate` | 42.92 | 50.82 | 33.36 | 1.52x |
| `blame Cargo.toml` | 11.47 | 9.20 | 11.35 | **0.81x** |
| `rev-list --count HEAD` | 9.31 | 9.11 | 7.11 | 1.28x |
| `diff-tree -r HEAD` | 5.03 | 4.93 | 4.88 | 1.01x |
| `show origin/main:.github/release-lines.json` | 4.90 | 4.87 | 4.95 | **0.98x** |

## Non-Regression & Release-Readiness Gates

- **Docker CLI UX & Zero-Kinetic (`cli-ux-docker-receipt.json`):** `6/6 PASS` (`overall_pass: true`, `zero_kinetic_leakage: PASS`).
- **Public Surface Drift (`public-surface-drift-check.py --strict`):** `0` errors, `0` warnings.
- **Symmetry Matrices (`verify/matrices/*.csv`):** `cli-git-help-matrix` (`195`), `daemon` (`39`), `gh-argv` (`98`), `hub` (`255`) — `Missing=0`, `Partial=0`.
- **Workspace & Packaging:** `18/18` crates preserved (zero Kinetic crates), `cargo package --workspace --no-verify` packaged `18/18` crates cleanly with zero yanked warnings.
- **Live Security Audit (`api.osv.dev`):** `140` external crates queried from `Cargo.lock` -> **`0` vulnerabilities**.
