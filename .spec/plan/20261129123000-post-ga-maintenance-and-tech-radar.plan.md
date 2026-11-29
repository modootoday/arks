---
id: plan:root/20261129123000
title: Post-GA maintenance plan — SSH test determinism, upstream tech radar, and Git pin gap baseline
status: active
created: 2026-11-29T12:30:00Z
updated: 2026-11-29T12:30:00Z
tags: [maintenance, ops, tech-radar, determinism, pin-advance]
verify: manual
rel:
  depends_on:
    - sot:root/post-ga-maintenance-and-tech-radar
    - sot:root/autonomous-operation
    - sot:root/clean-room-git-pin-advance
    - research:root/20261129123000
---

# Post-GA maintenance plan — SSH test determinism, upstream tech radar, and Git pin gap baseline

**Maintenance-mode plan** per [[sot:root/autonomous-operation]] §11. Does not reopen completed
delivery bars (`M0–M26`, `G0–G38`, `v1.0.0` GA, `v1.1.0`). Executes owner-approved P3
post-GA maintainability and upstream technology tracking work.

## Work units

| Unit | Scope | Acceptance |
|------|-------|------------|
| **M-P3.1** | Spec-first SoT (`sot:root/post-ga-maintenance-and-tech-radar`), maintenance plan, and Step-1 Git pin-advance gap baseline (`2.39.5` vs `2.56.1`) | All three Specfold documents pass `agy-governance-check.py gate`; zero fabricated Verified claims |
| **M-P3.2** | Eliminate `spawn_loopback_ssh` port-drop TOCTOU race and blind 30ms sleep in `crates/arks-server/src/ssh_serve.rs` | `serve_ssh_on_listener` accepts pre-bound `TcpListener`; `cargo clippy` + `fuzz_resilience` pass across Linux, macOS, Windows CI |
| **M-P3.3** | Implement `scripts/upstream-tech-radar.py` + `.github/workflows/upstream-radar.yml` (weekly + `workflow_dispatch`) | Live `workflow_dispatch` on `main` passes: OSV CVEs=0, MSRV 1.85 compiles, `untracked=0` git/gh inventory, Job Summary + JSON/MD artifact uploaded |
| **M-P3.4** | Verify live `nightly-cleanroom.yml` run (`v100`–`v170` gates + OSV + SBOM + all 8 receipt folders) | Run completes green with all 8 receipt dirs uploaded |
