---
id: plan:root/20261201120500
title: v1.0 dogfooding Cycle 2 — Pack A (R8-R9) empirical measurement, root-cause fixes, and v1.3.3 release
status: active
created: 2026-12-01T12:05:00Z
updated: 2026-12-01T12:05:00Z
tags: [v1, maintenance, dogfooding, pack-a, cycle-2, verification, release]
verify: manual
rel:
  depends_on:
    - sot:root/v1-dogfooding-maintenance-routine
    - plan:root/20261201081500
    - sot:root/agy-automated-development
    - sot:root/product-verification-clean-room
---

# `v1.0` dogfooding Cycle 2 — Pack A (`R8`–`R9`) measurement, improvement, and `v1.3.3` release plan

Repeatable Cycle 2 plan on feature-frozen `v1.0` (`1.x` GA LTS, starting from `v1.3.2` @ `83aa2f1f`),
governed by [[sot:root/v1-dogfooding-maintenance-routine]] v0.2.0. Expands real-world `arks`
dogfooding with **Pack A (`R8`–`R9`: advanced Git porcelain, patch exchange, and history tools)**,
retains `R1`–`R7` as mandatory regressions, captures unedited Docker clean-room + host advisory
baseline telemetry, resolves all discovered `P0`/`P1`/`P2` issues (plus Windows `arks-lease`
32-thread contention flakiness observed on `v1.0` CI), proves clean-room convergence, and ships
`v1.3.3` under owner-authorized `AUTO_RELEASE`.

## Phases and exit gates

| Phase | Lane | Target & Port Policy | Scope | Acceptance gate |
|-------|------|----------------------|-------|-----------------|
| **Phase 0** | `L-gov` | `--base v1.0`, `port/none` | Update `sot:root/v1-dogfooding-maintenance-routine` to v0.2.0 with Packs A–D and register this Cycle 2 plan | `scripts/arks-maint.sh gate --base origin/v1.0` PASS; PR merged |
| **Phase 1** | `L-verify` | `--base v1.0`, `port/none` | Extend `verify/scripts/run-v1-dogfood-routine.py` with `R8`–`R9` + `--pack` selector (`core`/`pack-a`/`all`), update `scripts/arks-maint.sh` & `.agents/skills/v1-arks-dogfooding/SKILL.md` | `R1`–`R7` backward-compatible; `R8`–`R9` execute with zero silent fallbacks and `git fsck --full --strict` oracle |
| **Phase 2** | `L-verify` | `--base v1.0`, `port/none` | Run unaltered `v1.3.2` binary across `R1`–`R9` in Docker clean-room (`authoritative`) and host (`advisory`); commit `.spec/evidence/<ts>-v1-dogfood-cycle-2-baseline/` | Unedited telemetry & friction ledger merged |
| **Phase 3** | `L-core`, `L-cli`, etc. | `--base v1.0`, `port/all-active` | Fix all discovered `P0`/`P1`/high-ROI `P2`/`P3` items (plus Windows `arks-lease` lock contention flake) bottom-up in atomic PRs, self-dogfooded via `scripts/arks-maint.sh` | Unit/integration tests + `fmt`/`clippy`/`test` + `arks` self-dogfood gate (`fallback_used=0`, `fsck` clean) |
| **Phase 4** | `L-verify` | `--base v1.0`, `port/none` | Clean-room + host convergence re-run (`R1`–`R9`), non-regression gates (symmetry, drift, OSV CVE-0, 18-crate packaging, zero Kinetic); commit `.spec/evidence/<ts>-v1-dogfood-cycle-2-convergence/` + `before-after.md` + `CHANGELOG.md` `[Unreleased]`; mark plan `done` | `P0=0`, `P1=0`, `fallback_used=0`, `git fsck` `0` errors across Docker & host |
| **Phase 5** | `L-gov` | `--base v1.0`, `port/none` | Owner-authorized `v1.3.3` release cut, annotated tag push, `release.yml` verification, GitHub Release + GHCR + Homebrew + Scoop + 4 OIDC registries approval & live verification | All 17 `release.yml` jobs + Homebrew/Scoop + live registry APIs verified at `1.3.3` |
