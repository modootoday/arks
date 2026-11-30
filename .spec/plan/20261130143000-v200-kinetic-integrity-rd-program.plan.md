---
id: plan:root/20261130143000
title: arks v2.0 Kinetic Engine Completeness and Integrity R&D Verification Plan (Wave 0-6 / G55-G60)
status: active
created: 2026-11-30T14:30:00Z
updated: 2026-11-30T14:30:00Z
tags: [plan, v2, kinetic, rd, integrity, g55, g56, g57, g58, g59, g60]
verify: manual
rel:
  depends_on:
    - sot:root/arks-v2-kinetic-completeness-and-integrity-verification
    - sot:root/arks-v2-nextgen-kinetic-architecture
    - sot:root/arks-repository-layout-and-history-preservation
    - sot:root/product-verification-clean-room
  governs:
    - .spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md
---

# `arks v2.0` Kinetic Completeness & Integrity R&D Program (`Wave 0–6` / `G55–G60`)

Executable Spec-First R&D roadmap for verifying the completeness and integrity of the `arks v2.0` Kinetic engine exclusively on the `v2.0` branch (`S-v2` session boundary). `main` and `v1.0` remain strictly untouched; zero version bump, zero promotion, and zero release tagging occur under this plan.

## Wave Schedule

| Wave | Branch (`--base v2.0`) | Gate | Disjoint Subagent Lanes (Tier A Hub-and-Spoke) | Port Policy |
|---|---|---|---|---|
| **Wave 0** | `agy/gov/v200-kinetic-integrity-rd-sot` | Spec-First | Integrator: R&D SoT, plan, architecture cross-link, `CHANGELOG.md` R&D alignment | `port/none` |
| **Wave 1** | `agy/feat/v200-g55-crash-durability-and-gc-safety` | **G55** | 1A `atomic.rs`+`store.rs` · 1B `journal.rs` (pin/epoch GC) · 1C `g55_crash_and_corruption_integrity.rs` + `research` audit | `port/none` |
| **Wave 2** | `agy/feat/v200-g56-dirstate-racy-git-and-entries` | **G56** | 2A `dirstate_v2.rs` (full stat + racy-git + special entries) · 2B `snapshot.rs` · 2C `g56_dirstate_racy_git_and_special_entries.rs` + `research` audit | `port/none` |
| **Wave 3** | `agy/feat/v200-g57-kmerge-algebraic-and-renames` | **G57** | 3A `conflict.rs`+`resolvers.rs` (rename/copy + criss-cross) · 3B `absorb.rs`+`split_fold.rs` · 3C `g57_kmerge_algebraic_laws_and_renames.rs` (10k seeds + git oracle) + `research` audit | `port/none` |
| **Wave 4** | `agy/feat/v200-g58-kdag-revset-differential-fuzz` | **G58** | 4A `dag.rs` (incremental + integrity + 0-FN Bloom) · 4B `arks-revset/src/*` (recursion/cycle/edge hardening) · 4C `g58_*` (5k AST fuzz + 100k DAG scale) + `research` audit | `port/none` |
| **Wave 5** | `agy/feat/v200-g59-vfs-posix-and-dynamic-watcher` | **G59** | 5A `fuse_proto.rs`+`projection.rs` (19 POSIX opcodes + `/dev/fuse` loop) · 5B `watcher.rs`+`lib.rs` (dynamic `inotify` + `IN_Q_OVERFLOW`) · 5C `g59_vfs_posix_lifecycle_and_watcher_stress.rs` + `research` audit | `port/none` |
| **Wave 6** | `agy/verify/v200-g60-state-machine-and-cleanroom` | **G60** | State-machine chaos oracle (`g60_kinetic_state_machine_chaos_oracle.rs`) + Docker clean-room runner (`run-v200-g55-g60-kinetic-integrity.sh`) + immutable `.spec/evidence/` receipts + SoT/`AGENTS.md` honesty update | `port/none` |

## Cross-Line Safety Rule

If any wave discovers a defect in a shared `v1.x`/`v2.0` crate (`arks-refs`, `arks-pack`, `arks-store`, `arks-server`, `arks-hub`, `arks-config`), that fix MUST be extracted into a dedicated atomic PR targeting `v2.0` with label `port/v1.0` or `port/all-active` so the centralized `auto-port.yml` control plane propagates it cleanly without mixing Kinetic commits.

## Per-Wave Exit Criteria

1. `python3 -I verify/scripts/agy-governance-check.py sweep` clean before branching.
2. All parallel lanes integrated cleanly; adversarial read-only `research` audit resolved (zero `.unwrap()`/`todo!()` in new production paths, zero Hangul, zero forbidden subprocesses).
3. `python3 -I verify/scripts/public-surface-drift-check.py --strict` PASS (`0` errors, `0` warnings).
4. `python3 -I verify/scripts/agy-governance-check.py gate --base origin/v2.0` PASS.
5. GitHub PR (`--base v2.0`) passes 100% of CI checks (`Port policy`, `agy hygiene`, `History`, `Public surface`, `lint`, `msrv 1.88`, `ubuntu-24.04`, `macos-15`, `windows-2025`, `clean-room image smoke`) before `--merge --delete-branch`.
