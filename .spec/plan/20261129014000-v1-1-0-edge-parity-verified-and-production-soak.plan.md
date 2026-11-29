---
id: plan:root/20261129014000
title: CLI edge-case parity, all-in-one TLS+SSH+LFS soak & Verified harmonization plan (P1–P4)
status: archived
created: 2026-11-29T01:40:00Z
updated: 2026-11-29T02:08:00Z
tags: [plan, verified, bisect, cherry-pick, lease, soak, sbom]
rel:
  implements:
    - sot:root/v1-1-0-edge-parity-verified-and-production-soak
---

# CLI edge-case parity, all-in-one TLS+SSH+LFS soak & Verified harmonization plan (P1–P4)

1. **Wave 0 (Spec-First) — DONE (PR #179):** Merged SoT [[sot:root/v1-1-0-edge-parity-verified-and-production-soak]] and this plan first.
2. **Wave 1 (P1 Implementation & Unit/CLI Tests) — DONE (PR #180):**
   - `crates/arks/src/cmd/bisect.rs`: implemented `bisect reset <commit>`, `bisect skip`, `bisect run` exit 125 (skip), multi-good `bisect start`, and `-- <pathspec>`.
   - `crates/arks/src/cmd/replay.rs`: implemented detached `HEAD` update support in `reset_hard`.
   - `crates/arks/src/cmd/lease.rs`: implemented `--json` structured output for `inspect`, `list`, and `expire`.
   - Added 4/4 CLI integration tests in `crates/arks/tests/p1_edge_parity_cli.rs`.
3. **Wave 2 (P2 + P3 + P4 Docker Clean-Room Soak, Claimed→Verified Harmonization & Nightly SBOM CI) — DONE:**
   - Fixed real TLS+SSH co-hosting repo-path parsing bug in `crates/arks/src/cmd/server.rs` discovered during all-in-one Docker E2E.
   - Executed `verify/scripts/run-v110-edge-parity-soak-cleanroom.sh` inside Docker `arks-verify-m1:0.1.0` (`p1_edge_parity_cli` 4/4 PASS, single-process TLS + In-Process SSH + Web UI + LFS + stock `git 2.39.5` clone/push/fsck PASS, 128-request TLS soak `fd_before=5`, `fd_after=5`, `fd_delta=0` PASS).
   - Landed receipt in `.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/`.
   - Promoted 8 cumulative SoTs (`v0-2-0`–`v0-9-0`) and `verify/matrices/hub-gh-arks-e2e-matrix.csv` (171/171) to **Verified (Docker)**; cleaned stale note in `verify/matrices/daemon-git-arks-e2e-matrix.csv`.
   - Extended `.github/workflows/nightly-cleanroom.yml` with CycloneDX SBOM generation, `hub` matrix `171/171 Verified` assertion, and P1–P4 clean-room gate; updated `docs/completion.md`.
