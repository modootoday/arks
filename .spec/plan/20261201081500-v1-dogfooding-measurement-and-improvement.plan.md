---
id: plan:root/20261201081500
title: v1.0 dogfooding maintenance routine — empirical measurement and root-cause improvement
status: done
created: 2026-12-01T08:15:00Z
updated: 2026-12-01T09:40:00Z
tags: [v1, maintenance, dogfooding, telemetry, verification, improvement]
verify: manual
rel:
  depends_on:
    - sot:root/v1-dogfooding-maintenance-routine
    - sot:root/cloud-agent-dropin
    - sot:root/agy-automated-development
    - sot:root/autonomous-operation
    - sot:root/product-verification-clean-room
---

# `v1.0` dogfooding maintenance routine — empirical measurement and improvement plan

**Maintenance-mode plan (Done)** on the feature-frozen `v1.0` (`1.x` GA LTS) branch governed by
[[sot:root/v1-dogfooding-maintenance-routine]]. Introduces a real `arks` dogfooding routine
layer for `v1.0` maintenance, captures an unedited baseline friction ledger, resolves all
discovered `P0`/`P1`/`P2` defects with regression tests, and proves convergence in Docker
clean-room and host real-repository runs.

## Waves and exit gates

| Wave | Lane | Target & Port Policy | Scope | Status & Receipt |
|------|------|----------------------|-------|------------------|
| **Wave 0** | `L-gov` | `--base v1.0`, `port/none` | Land `sot:root/v1-dogfooding-maintenance-routine` and this plan | **Done** (`PR #360`, merged `586f130a`) |
| **Wave 1** | `L-verify` | `--base v1.0`, `port/none` | Engine injection in `verify/scripts/agy-governance-check.py` (`--vcs-bin`, `--forge-bin`, `--dogfood-log`); harness `verify/scripts/run-v1-dogfood-routine.py` (`R1`–`R7`) + `scripts/arks-maint.sh` + `.agents/skills/v1-arks-dogfooding/SKILL.md` | **Done** (`PR #362`, merged `ef15a5e9`) |
| **Wave 2** | `L-verify` | `--base v1.0`, `port/none` | Run unaltered baseline across host real-repo (advisory) and Docker clean-room (authoritative); commit `.spec/evidence/20261201083500-v1-dogfooding-baseline/` | **Done** (`PR #363`, merged `747a6766`; Docker `P0=0/P1=13/P2=6/P3=1`, host `P0=0/P1=13/P2=7/P3=1`) |
| **Wave 3** | `L-core`, `L-hub`, `L-cli` | `--base v1.0`, `port/all-active` | Fix all `P0`/`P1`/`P2` friction items bottom-up (1 PR = 1 concern), self-dogfooding each PR with `scripts/arks-maint.sh` | **Done** (`PR #364` `208411ce` Track A core/shallow/remote; `PR #367` `200c3c6c` Track B hub parity; `PR #370` `de0e5aa4` Track C shim/doctor/lease) |
| **Wave 4** | `L-verify` | `--base v1.0`, `port/none` | Docker clean-room + host real-repo re-measurement; symmetry, strict drift, OSV CVE-0, 18-crate packaging, zero Kinetic; commit `.spec/evidence/20261201093700-v1-dogfooding-convergence/`, update `CHANGELOG.md` `[Unreleased]`, close plan (stop before A2 tag/release) | **Done** (`Docker P0=0/P1=0/P2=0/P3=1`, `88/89`; `host P0=0/P1=0/P2=0/P3=1`, `89/90`; `fallback_used=0`; `fsck=0/4`) |
