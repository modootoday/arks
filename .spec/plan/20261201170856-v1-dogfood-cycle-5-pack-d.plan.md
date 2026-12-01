---
id: plan:root/20261201170856
title: v1.0 dogfooding Cycle 5 — Pack D (R14-R15) concurrency, worktrees, leases, locks, IDE porcelain, and edge paths
status: active
created: 2026-12-01T17:08:56Z
updated: 2026-12-01T17:08:56Z
tags: [v1, maintenance, dogfooding, pack-d, cycle-5, concurrency, worktree, lease, lock, porcelain, unicode, symlink, crlf, release]
verify: manual
rel:
  depends_on:
    - sot:root/v1-dogfooding-maintenance-routine
    - plan:root/20261201155500
    - sot:root/agy-automated-development
    - sot:root/product-verification-clean-room
---

# `v1.0` dogfooding Cycle 5 — Pack D (`R14`–`R15`) measurement, improvement, and `v1.3.6` release plan

Repeatable Cycle 5 plan on feature-frozen `v1.0` (`1.x` GA LTS, starting from `v1.3.5` @ `00a3b107`),
governed by [[sot:root/v1-dogfooding-maintenance-routine]] v0.2.0. Expands real-world `arks`
dogfooding with **Pack D (`R14`–`R15`: Multi-Session Concurrency, IDE Drop-In & Edge Paths)** while
retaining `R1`–`R13` (Core + Pack A + Pack B + Pack C) as mandatory regressions, captures unedited
Docker clean-room + host advisory baseline telemetry, fixes all discovered `P0`/`P1`/high-ROI
`P2`/`P3` issues in atomic `port/all-active` PRs, proves clean-room convergence, and ships `v1.3.6`
under owner-authorized `AUTO_RELEASE` (or skips an empty release per `STOP_ON_ZERO_NEW_FINDINGS`
if zero new `P0`/`P1`/`P2` defects and zero CI issues are discovered).

## Primary sources

- Git linked worktrees & concurrent session layout — https://git-scm.com/docs/git-worktree , https://git-scm.com/docs/gitrepository-layout
- Git machine-readable NUL-delimited (`-z`) porcelain (`status --porcelain=v2`, `diff --raw`, `ls-files`) — https://git-scm.com/docs/git-status , https://git-scm.com/docs/git-diff , https://git-scm.com/docs/git-ls-files
- Git file modes (symlinks `120000`, executables `100755`), `update-index`, and `.gitattributes` CRLF/text handling — https://git-scm.com/docs/git-update-index , https://git-scm.com/docs/gitattributes
- Durable v1 `arks lease` and stale lock recovery (`arks lock inspect`/`clear --stale`) — [[sot:root/arks-lease]] , [[sot:root/multi-agent-git-concurrency-scenarios]]

## Phases and exit gates

| Phase | Lane | Target & Port Policy | Scope | Acceptance gate |
|-------|------|----------------------|-------|-----------------|
| **Phase 0** | `L-gov` | `--base v1.0`, `port/none` | Register this Cycle 5 Pack D plan after clean Step 0 sweep | `scripts/arks-maint.sh gate --base origin/v1.0` PASS; PR merged |
| **Phase 1** | `L-verify` | `--base v1.0`, `port/none` | Extend `verify/scripts/run-v1-dogfood-routine.py` with `R14`–`R15` + `--pack pack-d`, update `scripts/arks-maint.sh` & `.agents/skills/v1-arks-dogfooding/SKILL.md` | `R1`–`R13` preserved; `R14`–`R15` execute with zero harness errors, `fallback_used=0`, and `git fsck --full --strict` oracle |
| **Phase 2** | `L-verify` | `--base v1.0`, `port/none` | Run unaltered `v1.3.5` release binary across `R1`–`R15` in Docker clean-room (`authoritative`) and host (`advisory`, `env -u GH_TOKEN -u GITHUB_TOKEN`); commit `.spec/evidence/<ts>-v1-dogfood-cycle-5-baseline/` | Unedited telemetry & friction ledger merged |
| **Phase 3** | Disjoint `L-*` | `--base v1.0`, `port/all-active` | Fix all discovered `P0`/`P1`/high-ROI `P2`/`P3` items bottom-up in disjoint-lane atomic PRs (skipped if `P0=0`, `P1=0`, `P2=0`) | `fmt`/`clippy`/`test` + `arks` self-dogfood gate (`fallback_used=0`, `fsck` clean) + CI green |
| **Phase 4** | `L-verify` | `--base v1.0`, `port/none` | Clean-room + host convergence re-run (`R1`–`R15`), CLI UX (`6/6 PASS`), non-regression gates (drift, symmetry CSV, OSV CVE-0, 18-crate packaging, zero Kinetic); commit `.spec/evidence/<ts>-v1-dogfood-cycle-5-convergence/` + `before-after.md` + `CHANGELOG.md` `[Unreleased]`; mark plan `done` | `P0=0`, `P1=0`, `fallback_used=0`, `git fsck` `0` errors across Docker & host |
| **Phase 5** | `L-gov` | `--base v1.0`, `port/none` | Owner-authorized `v1.3.6` release cut (if fixes landed; skipped when zero new findings), annotated tag, `release.yml`, GitHub Release + GHCR + Homebrew + Scoop + OIDC approval & live verification | All 17 `release.yml` jobs + Homebrew/Scoop + live registry APIs verified (or zero-finding release skip recorded) |
