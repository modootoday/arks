---
id: plan:root/20261129150000
title: Post-GA maintenance plan — overload stress harness (Phase 1–2: S1, S2, S3, S5)
status: active
created: 2026-11-29T15:00:00Z
updated: 2026-11-29T15:00:00Z
tags: [maintenance, stress, overload, chaos, docker, verification]
verify: manual
rel:
  depends_on:
    - sot:root/stress-overload-verification
    - sot:root/autonomous-operation
    - sot:root/product-verification-clean-room
---

# Post-GA maintenance plan — overload stress harness (Phase 1–2: S1, S2, S3, S5)

**Maintenance-mode plan** per [[sot:root/autonomous-operation]] §11. Implements Phases 1–2 of the
owner-approved overload stress testing roadmap without reopening completed GA delivery bars.

## Work units

| Unit | Scope | Acceptance |
|------|-------|------------|
| **ST-1** | Spec-first SoT (`sot:root/stress-overload-verification`) and maintenance plan | Passes `agy-governance-check.py gate`; honesty boundaries explicit |
| **ST-2** | Build Docker cgroup-isolated stress harness (`verify/stress/Dockerfile`, `verify/stress/stress_runner.py`, `verify/stress/run-stress-docker.sh`) covering `S1`, `S2`, `S3`, and `S5` | Syntax clean; builds against `ghcr.io/modootoday/arks:1.2.0` or custom local binary |
| **ST-3** | Execute live cgroup-capped Docker overload benchmark (`--profile overload`) against `arks v1.2.0` | Produces real `receipt.json`, `telemetry.csv`, `report.md` with honest bottleneck & invariant findings |
| **ST-4** | Merge PR cleanly and present measured breaking-point results + Phase 4 tuning candidates to owner | PR CI green; zero fabricated metrics |
