---
id: plan:root/20261201202000
title: v1.0 dogfooding Cycle 6 — Pack E (R16-R17) config includeIf, gitignore, rebase autosquash, hooks, ops, and R7 perf batch
status: active
created: 2026-12-01T20:20:00Z
updated: 2026-12-01T20:20:00Z
tags: [v1, maintenance, dogfooding, pack-e, cycle-6, config, includeif, gitignore, rebase, autosquash, hooks, perf, batch-unreleased]
verify: manual
rel:
  depends_on:
    - sot:root/v1-dogfooding-maintenance-routine
    - sot:root/external-distribution-and-registry-publishing
    - plan:root/20261201170856
    - sot:root/agy-automated-development
    - sot:root/product-verification-clean-room
---

# `v1.0` dogfooding Cycle 6 — Pack E (`R16`–`R17`) measurement, root-cause fixes, `R7` perf, and `BATCH_UNRELEASED` convergence

Repeatable Cycle 6 plan on feature-frozen `v1.0` (`1.x` GA LTS, starting from `v1.3.6` @ `758cc92a`),
governed by [[sot:root/v1-dogfooding-maintenance-routine]] v0.4.0 and
[[sot:root/external-distribution-and-registry-publishing]] §5 (`RELEASE_MODE: BATCH_UNRELEASED`).
Expands real-world `arks` dogfooding with **Pack E (`R16`–`R17`: Power-User Config `includeIf`,
`.gitignore`, Interactive Rebase `--autosquash`, Hooks, Advanced Stash & Server Webhook Ops)**
while retaining `R1`–`R15` as mandatory regressions, captures unedited Docker clean-room + host
advisory baseline telemetry, lands atomic `port/all-active` root-cause fixes (`arks-config`
`includeIf`, `rebase --autosquash`, Cycle 5 `R7` `grep`/`diff --stat`/`log` latency hotspots, and
all discovered `R16`/`R17` `P0`/`P1` defects), proves authoritative Docker clean-room convergence,
and batches verified entries under `CHANGELOG.md` `## [Unreleased]` without cutting a premature tag
during the 7-day regular patch cooldown.

## Primary sources

- Git config conditional includes (`[include]`, `[includeIf "gitdir:..."]`, `[includeIf "onbranch:..."]`) — https://git-scm.com/docs/git-config
- Git ignore precedence rules and `check-ignore` — https://git-scm.com/docs/gitignore , https://git-scm.com/docs/git-check-ignore
- Git interactive rebase, `--autosquash`, `--onto`, `--update-refs`, and `range-diff` — https://git-scm.com/docs/git-rebase , https://git-scm.com/docs/git-range-diff
- Git `.mailmap`, hooks (`core.hooksPath`), `stash`, `worktree`, `submodule`, and `maintenance` — https://git-scm.com/docs/gitmailmap , https://git-scm.com/docs/githooks , https://git-scm.com/docs/git-stash , https://git-scm.com/docs/git-worktree , https://git-scm.com/docs/git-submodule , https://git-scm.com/docs/git-maintenance

## Phases and exit gates

| Phase | Lane | Target & Port Policy | Scope | Acceptance gate |
|-------|------|----------------------|-------|-----------------|
| **Phase 0** | `L-gov` | `--base v1.0`, `port/none` | Register this Cycle 6 Pack E plan and update `v1-dogfooding-maintenance-routine.sot.md` v0.4.0 | `scripts/arks-maint.sh gate --base origin/v1.0 --skip-rust` PASS; PR merged |
| **Phase 1** | `L-verify` | `--base v1.0`, `port/none` | Extend `verify/scripts/run-v1-dogfood-routine.py` with `R16`–`R17` + `--pack pack-e`, update `scripts/arks-maint.sh` & `.agents/skills/v1-arks-dogfooding/SKILL.md` | `R1`–`R15` preserved; `R16`–`R17` execute cleanly with `fallback_used=0` and `git fsck --full --strict` oracle |
| **Phase 2** | `L-verify` | `--base v1.0`, `port/none` | Run unaltered `v1.3.6` release binary across `R1`–`R17` in Docker clean-room (`authoritative`) and host (`advisory`); commit `.spec/evidence/<ts>-v1-dogfood-cycle-6-baseline/` | Unedited telemetry & friction ledger merged |
| **Phase 3** | Disjoint `L-*` | `--base v1.0`, `port/all-active` | Atomic fixes: `L-core` `arks-config` `includeIf`; `L-cli` `rebase --autosquash` + all `R16`/`R17` `P0`/`P1` findings; `L-cli` `R7` `grep`/`diff --stat`/`log` perf optimization | `fmt`/`clippy`/`test` + `arks` self-dogfood gate (`fallback_used=0`, `fsck` clean) + full cross-OS CI green |
| **Phase 4** | `L-verify` | `--base v1.0`, `port/none` | Clean-room + host convergence re-run (`R1`–`R17`), CLI UX (`6/6 PASS`), non-regression gates (drift, symmetry CSV, OSV CVE-0, 18-crate packaging, zero Kinetic); commit `.spec/evidence/<ts>-v1-dogfood-cycle-6-convergence/` + `before-after.md` + `CHANGELOG.md` `## [Unreleased]`; mark plan `done` | `P0=0`, `P1=0`, `P2=0`, `fallback_used=0`, `git fsck` `0` errors across Docker & host; **no premature tag** (`BATCH_UNRELEASED`) |
