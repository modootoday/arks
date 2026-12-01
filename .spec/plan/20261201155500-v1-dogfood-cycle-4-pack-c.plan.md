---
id: plan:root/20261201155500
title: v1.0 dogfooding Cycle 4 — Pack C (R12-R13) signing, SSH, daemon, self-hosted server, and forge E2E
status: active
created: 2026-12-01T15:55:00Z
updated: 2026-12-01T15:55:00Z
tags: [v1, maintenance, dogfooding, pack-c, cycle-4, ssh-signing, ssh-transport, daemon, serve, forge, release]
verify: manual
rel:
  depends_on:
    - sot:root/v1-dogfooding-maintenance-routine
    - plan:root/20261201142500
    - sot:root/agy-automated-development
    - sot:root/product-verification-clean-room
---

# `v1.0` dogfooding Cycle 4 — Pack C (`R12`–`R13`) measurement, improvement, and `v1.3.5` release plan

Repeatable Cycle 4 plan on feature-frozen `v1.0` (`1.x` GA LTS, starting from `v1.3.4` @ `cc1ae2b6`),
governed by [[sot:root/v1-dogfooding-maintenance-routine]] v0.2.0. Expands real-world `arks`
dogfooding with **Pack C (`R12`–`R13`: Signing, SSH, Self-Hosted Server & Forge E2E)** while retaining
`R1`–`R11` (Core + Pack A + Pack B) as mandatory regressions, captures unedited Docker clean-room +
host advisory baseline telemetry, fixes all discovered `P0`/`P1`/high-ROI `P2`/`P3` issues in atomic
`port/all-active` PRs, proves clean-room convergence, and ships `v1.3.5` under owner-authorized
`AUTO_RELEASE` (or skips release if zero new `P0`/`P1`/`P2` defects are found).

## Primary sources

- Git signature format & SSH signing — https://git-scm.com/docs/gitformat-signature , https://git-scm.com/docs/git-commit , https://git-scm.com/docs/git-verify-commit , https://git-scm.com/docs/git-tag , https://git-scm.com/docs/git-verify-tag
- Git pack protocol over SSH & `git://` daemon — https://git-scm.com/docs/gitprotocol-pack , https://git-scm.com/docs/git-daemon
- GitHub REST / rulesets / webhooks semantics — https://docs.github.com/en/rest , https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets
- OpenAPI 3.1 & RFC 9457 Problem Details — https://spec.openapis.org/oas/v3.1.0 , https://www.rfc-editor.org/rfc/rfc9457

## Phases and exit gates

| Phase | Lane | Target & Port Policy | Scope | Acceptance gate |
|-------|------|----------------------|-------|-----------------|
| **Phase 0** | `L-gov` | `--base v1.0`, `port/none` | Register this Cycle 4 Pack C plan after clean Step 0 sweep | `scripts/arks-maint.sh gate --base origin/v1.0` PASS; PR merged |
| **Phase 1** | `L-verify` | `--base v1.0`, `port/none` | Extend `verify/scripts/run-v1-dogfood-routine.py` with `R12`–`R13` + `--pack pack-c`, update `scripts/arks-maint.sh` & `.agents/skills/v1-arks-dogfooding/SKILL.md` | `R1`–`R11` preserved; `R12`–`R13` execute with zero harness errors, `fallback_used=0`, and `git fsck --full --strict` oracle |
| **Phase 2** | `L-verify` | `--base v1.0`, `port/none` | Run unaltered `v1.3.4` release binary across `R1`–`R13` in Docker clean-room (`authoritative`) and host (`advisory`, `env -u GH_TOKEN -u GITHUB_TOKEN`); commit `.spec/evidence/<ts>-v1-dogfood-cycle-4-baseline/` | Unedited telemetry & friction ledger merged |
| **Phase 3** | Disjoint `L-*` | `--base v1.0`, `port/all-active` | Fix all discovered `P0`/`P1`/high-ROI `P2`/`P3` items bottom-up in disjoint-lane atomic PRs | `fmt`/`clippy`/`test` + `arks` self-dogfood gate (`fallback_used=0`, `fsck` clean) + CI green |
| **Phase 4** | `L-verify` | `--base v1.0`, `port/none` | Clean-room + host convergence re-run (`R1`–`R13`), CLI UX (`6/6 PASS`), non-regression gates (drift, symmetry CSV, OSV CVE-0, 18-crate packaging, zero Kinetic); commit `.spec/evidence/<ts>-v1-dogfood-cycle-4-convergence/` + `before-after.md` + `CHANGELOG.md` `[Unreleased]`; mark plan `done` | `P0=0`, `P1=0`, `fallback_used=0`, `git fsck` `0` errors across Docker & host |
| **Phase 5** | `L-gov` | `--base v1.0`, `port/none` | Owner-authorized `v1.3.5` release cut (if fixes landed), annotated tag, `release.yml`, GitHub Release + GHCR + Homebrew + Scoop + OIDC approval & live verification | All 17 `release.yml` jobs + Homebrew/Scoop + live registry APIs verified |
