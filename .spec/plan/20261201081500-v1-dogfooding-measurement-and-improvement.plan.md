---
id: plan:root/20261201081500
title: v1.0 dogfooding maintenance routine — empirical measurement and root-cause improvement
status: active
created: 2026-12-01T08:15:00Z
updated: 2026-12-01T08:15:00Z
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

**Maintenance-mode plan** on the feature-frozen `v1.0` (`1.x` GA LTS) branch governed by
[[sot:root/v1-dogfooding-maintenance-routine]]. Introduces a real `arks` dogfooding routine
layer for `v1.0` maintenance, captures an unedited baseline friction ledger, resolves all
discovered `P0`/`P1` (and high-ROI `P2`/`P3`) defects with regression tests, and proves
convergence in Docker clean-room.

## Waves and exit gates

| Wave | Lane | Target & Port Policy | Scope | Acceptance gate |
|------|------|----------------------|-------|-----------------|
| **Wave 0** | `L-gov` | `--base v1.0`, `port/none` | Land `sot:root/v1-dogfooding-maintenance-routine` and this plan | `agy-governance-check.py gate --base origin/v1.0` PASS; PR merged |
| **Wave 1** | `L-verify` | `--base v1.0`, `port/none` | Engine injection in `verify/scripts/agy-governance-check.py` (`--vcs-bin`, `--forge-bin`, `--dogfood-log`); harness `verify/scripts/run-v1-dogfood-routine.py` (`R1`–`R7`) + `scripts/arks-maint.sh` + `.agents/skills/v1-arks-dogfooding/SKILL.md` | Backward-compatible CI green; harness runs `R1`–`R7` with zero silent fallbacks |
| **Wave 2** | `L-verify` | `--base v1.0`, `port/none` | Run unaltered baseline across host real-repo (advisory) and Docker clean-room (authoritative); commit `.spec/evidence/<ts>-v1-dogfooding-baseline/` | Unedited `summary.json`, `telemetry.jsonl`, `friction-ledger.md`, `venue-note.txt` merged |
| **Wave 3** | `L-core`, `L-remote`, `L-hub`, `L-cli` | `--base v1.0`, `port/all-active` | Fix all `P0`/`P1` and high-ROI `P2`/`P3` friction items bottom-up (1 PR = 1 concern), self-dogfooding each PR with the Wave 1 routine | Unit/integration tests + `cargo fmt`/`clippy`/`test` + `arks` routine gate (`fallback_used=0`, `git fsck --strict` clean) |
| **Wave 4** | `L-verify` | `--base v1.0`, `port/none` | Docker clean-room + host real-repo re-measurement; pin `2.39.5` symmetry, strict drift, OSV CVE-0, 18-crate dry-run, zero Kinetic; commit `.spec/evidence/<ts>-v1-dogfooding-convergence/`, update `CHANGELOG.md` `[Unreleased]`, close plan | `P0=0`, `P1=0`, `fallback_used=0` on `sweep`+`gate`, `fsck=0`, all CI green; stop before A2 tag/release |
