---
id: plan:root/20261130143000
title: arks v2.0 Kinetic Engine Completeness and Integrity R&D Verification Plan (Wave 0-6 / G55-G60)
status: active
created: 2026-11-30T14:30:00Z
updated: 2026-11-30T21:10:00Z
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

Executable Spec-First R&D roadmap for verifying the completeness and integrity of the `arks v2.0` Kinetic engine exclusively on the `v2.0` branch (`S-v2` session boundary). `main` and `v1.0` remain strictly untouched (`Cargo.toml` frozen at `1.3.0`); zero version bump, zero promotion, and zero release tagging occur under this plan.

**Execution status: COMPLETE ON `v2.0` (Waves 0–6 + isolated shared-core fix PR #331; `G55–G60` Docker clean-room PASS per `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json`).** Release promotion remains strictly Level A2 (owner-only).

## Wave Schedule

| Wave | Branch (`--base v2.0`) | Gate | Status & Merged PR | Port Policy |
|---|---|---|---|---|
| **Wave 0** | `agy/gov/v200-kinetic-integrity-rd-sot` | Spec-First | **Done** (`PR #312`, 11/11 CI GREEN) | `port/none` |
| **Wave 1** | `agy/feat/v200-g55-crash-durability-and-gc-safety` | **G55** | **Done** (`PR #315`, 11/11 CI GREEN; clean-room PASS) | `port/none` |
| **Wave 2** | `agy/feat/v200-g56-dirstate-racy-git-and-entries` | **G56** | **Done** (`PR #317`, 11/11 CI GREEN; clean-room PASS) | `port/none` |
| **Wave 3** | `agy/feat/v200-g57-kmerge-algebraic-and-renames` | **G57** | **Done** (`PR #319`, 11/11 CI GREEN; clean-room PASS) | `port/none` |
| **Wave 4** | `agy/feat/v200-g58-kdag-revset-differential-fuzz` | **G58** | **Done** (`PR #322`, 11/11 CI GREEN; clean-room PASS) | `port/none` |
| **Wave 5** | `agy/feat/v200-g59-vfs-posix-and-dynamic-watcher` | **G59** | **Done** (`PR #327`, 11/11 CI GREEN; clean-room PASS; `/dev/fuse` host-gated) | `port/none` |
| **Shared-Core Fix** | `agy/fix/v200-receive-pack-thin-delta-unpack` | `G60`-found | **Done** (`PR #331`, 11/11 CI GREEN; thin-pack `REF_DELTA` unpack in `arks-pack` + `arks-server`) | `port/all-active` |
| **Wave 6** | `agy/verify/v200-g60-state-machine-and-cleanroom` | **G60** | **Done** (`G55–G60` receipt `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` + `arks-stress` 1 GiB cgroup PASS) | `port/none` |

## Cross-Line Safety Rule

If any wave discovers a defect in a shared `v1.x`/`v2.0` crate (`arks-refs`, `arks-pack`, `arks-store`, `arks-server`, `arks-hub`, `arks-config`), that fix MUST be extracted into a dedicated atomic PR targeting `v2.0` with label `port/v1.0` or `port/all-active` so the centralized `auto-port.yml` control plane propagates it cleanly without mixing Kinetic commits (exercised cleanly by `PR #331` for thin-pack `REF_DELTA` unpacking).

## Per-Wave Exit Criteria

1. `python3 -I verify/scripts/agy-governance-check.py sweep` clean before branching.
2. All parallel lanes integrated cleanly; adversarial read-only `research` audit resolved (zero `.unwrap()`/`todo!()` in new production paths, zero Hangul, zero forbidden subprocesses).
3. `python3 -I verify/scripts/public-surface-drift-check.py --strict` PASS (`0` errors, `0` warnings).
4. `python3 -I verify/scripts/agy-governance-check.py gate --base origin/v2.0` PASS.
5. GitHub PR (`--base v2.0`) passes 100% of CI checks (`Port policy`, `agy hygiene`, `History`, `Public surface`, `lint`, `msrv 1.88`, `ubuntu-24.04`, `macos-15`, `windows-2025`, `clean-room image smoke`) before `--merge --delete-branch`.
