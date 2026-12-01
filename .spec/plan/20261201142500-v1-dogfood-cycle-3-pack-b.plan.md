---
id: plan:root/20261201142500
title: v1.0 dogfooding Cycle 3 — Pack B (R10-R11) scale, storage formats, LFS measurement, fixes, and v1.3.4 release
status: active
created: 2026-12-01T14:25:00Z
updated: 2026-12-01T14:25:00Z
tags: [v1, maintenance, dogfooding, pack-b, cycle-3, submodules, sparse-checkout, lfs, reftable, sha256, release]
verify: manual
rel:
  depends_on:
    - sot:root/v1-dogfooding-maintenance-routine
    - plan:root/20261201120500
    - sot:root/agy-automated-development
    - sot:root/product-verification-clean-room
---

# `v1.0` dogfooding Cycle 3 — Pack B (`R10`–`R11`) measurement, improvement, and `v1.3.4` release plan

Repeatable Cycle 3 plan on feature-frozen `v1.0` (`1.x` GA LTS, starting from `v1.3.3` @ `e854cb35`),
governed by [[sot:root/v1-dogfooding-maintenance-routine]] v0.2.0. Expands real-world `arks`
dogfooding with **Pack B (`R10`–`R11`: Scale, Monorepo, Storage Formats & LFS)** while retaining
`R1`–`R9` (Core + Pack A) as mandatory regressions, captures unedited Docker clean-room + host
advisory baseline telemetry, fixes all discovered `P0`/`P1`/high-ROI `P2`/`P3` issues in atomic
`port/all-active` PRs, proves clean-room convergence, and ships `v1.3.4` under owner-authorized
`AUTO_RELEASE` (or skips release if zero new `P0`/`P1`/`P2` defects are found).

## Primary sources

- Git submodules — https://git-scm.com/docs/git-submodule
- Git sparse-checkout — https://git-scm.com/docs/git-sparse-checkout
- Git partial clone (`--filter`) — https://git-scm.com/docs/partial-clone
- Git LFS specification — https://github.com/git-lfs/git-lfs/tree/main/docs/api
- Git reftable format & `git-refs` — https://git-scm.com/docs/reftable , https://git-scm.com/docs/git-refs
- Git SHA-256 object format — https://git-scm.com/docs/hash-function-transition
- Git `gc`, `repack`, `commit-graph`, `multi-pack-index` — https://git-scm.com/docs/git-gc , https://git-scm.com/docs/git-repack , https://git-scm.com/docs/git-commit-graph , https://git-scm.com/docs/git-multi-pack-index

## Phases and exit gates

| Phase | Lane | Target & Port Policy | Scope | Acceptance gate |
|-------|------|----------------------|-------|-----------------|
| **Phase 0** | `L-gov` | `--base v1.0`, `port/none` | Register this Cycle 3 Pack B plan after clean Step 0 sweep | `scripts/arks-maint.sh gate --base origin/v1.0` PASS; PR merged |
| **Phase 1** | `L-verify` | `--base v1.0`, `port/none` | Extend `verify/scripts/run-v1-dogfood-routine.py` with `R10`–`R11` + `--pack pack-b`, update `scripts/arks-maint.sh` & `.agents/skills/v1-arks-dogfooding/SKILL.md` | `R1`–`R9` preserved; `R10`–`R11` execute with zero harness errors, `fallback_used=0`, and `git fsck --full --strict` oracle |
| **Phase 2** | `L-verify` | `--base v1.0`, `port/none` | Run unaltered `v1.3.3` release binary across `R1`–`R11` in Docker clean-room (`authoritative`) and host (`advisory`, `env -u GH_TOKEN -u GITHUB_TOKEN`); commit `.spec/evidence/<ts>-v1-dogfood-cycle-3-baseline/` | Unedited telemetry & friction ledger merged |
| **Phase 3** | Disjoint `L-*` | `--base v1.0`, `port/all-active` | Fix all discovered `P0`/`P1`/high-ROI `P2`/`P3` items bottom-up in disjoint-lane atomic PRs | `fmt`/`clippy`/`test` + `arks` self-dogfood gate (`fallback_used=0`, `fsck` clean) + CI green |
| **Phase 4** | `L-verify` | `--base v1.0`, `port/none` | Clean-room + host convergence re-run (`R1`–`R11`), CLI UX (`6/6 PASS`), non-regression gates (drift, symmetry CSV, OSV CVE-0, 18-crate packaging, zero Kinetic); commit `.spec/evidence/<ts>-v1-dogfood-cycle-3-convergence/` + `before-after.md` + `CHANGELOG.md` `[Unreleased]`; mark plan `done` | `P0=0`, `P1=0`, `fallback_used=0`, `git fsck` `0` errors across Docker & host |
| **Phase 5** | `L-gov` | `--base v1.0`, `port/none` | Owner-authorized `v1.3.4` release cut (if fixes landed), annotated tag, `release.yml`, GitHub Release + GHCR + Homebrew + Scoop + OIDC approval & live verification | All 17 `release.yml` jobs + Homebrew/Scoop + live registry APIs verified |
