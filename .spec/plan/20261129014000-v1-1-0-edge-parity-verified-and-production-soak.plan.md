---
id: plan:root/20261129014000
title: CLI edge-case parity, all-in-one TLS+SSH+LFS soak & Verified harmonization plan (P1–P4)
status: active
created: 2026-11-29T01:40:00Z
updated: 2026-11-29T01:40:00Z
tags: [plan, verified, bisect, cherry-pick, lease, soak, sbom]
rel:
  implements:
    - sot:root/v1-1-0-edge-parity-verified-and-production-soak
---

# CLI edge-case parity, all-in-one TLS+SSH+LFS soak & Verified harmonization plan (P1–P4)

1. **Wave 0 (Spec-First):** Merge SoT [[sot:root/v1-1-0-edge-parity-verified-and-production-soak]] and this plan first.
2. **Wave 1 (P1 Implementation & Unit/CLI Tests):**
   - `crates/arks/src/cmd/bisect.rs`: implement `bisect reset <commit>`, `bisect skip`, `bisect run` exit 125 (skip), multi-good `bisect start`, and `-- <pathspec>`.
   - `crates/arks/src/cmd/replay.rs`: implement `cherry-pick -m <parent-number>` and detached `HEAD` update support.
   - `crates/arks/src/cmd/lease.rs`: implement `--json` structured output for `inspect`, `list`, and `expire`.
   - Add thorough CLI integration tests covering all P1 features against real Git repositories.
3. **Wave 2 (P2 + P3 + P4 Docker Clean-Room Soak, Claimed→Verified Harmonization & Nightly SBOM CI):**
   - Add `verify/scripts/run-v110-edge-parity-soak-cleanroom.sh` testing P1 CLI edge cases, single-process all-in-one TLS + In-Process SSH + Web UI + LFS with stock `git 2.39.5`, and 120+ request RSS/FD soak inside Docker `arks-verify-m1:0.1.0`.
   - Land receipt in `.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/`.
   - Promote `v0-2-0`–`v0-9-0` SoTs and `verify/matrices/hub-gh-arks-e2e-matrix.csv` (171/171) to **Verified (Docker)**; clean stale note in `verify/matrices/daemon-git-arks-e2e-matrix.csv`.
   - Extend `.github/workflows/nightly-cleanroom.yml` with CycloneDX/cargo-metadata SBOM inventory, `hub` matrix `Verified` check, and P1–P4 clean-room gate; update `docs/completion.md`.
