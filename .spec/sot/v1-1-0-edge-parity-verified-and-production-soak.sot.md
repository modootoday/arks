---
id: sot:root/v1-1-0-edge-parity-verified-and-production-soak
title: CLI edge-case parity, all-in-one TLS+SSH+LFS soak, and Claimed-to-Verified harmonization (P1–P4)
status: active
created: 2026-11-29T01:40:00Z
updated: 2026-11-29T02:08:00Z
tags: [sot, verified, bisect, cherry-pick, lease, soak, tls, ssh, sbom]
rel:
  depends_on:
    - sot:root/v1-0-0-zero-partial-and-verified-promotion
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261129014000-v1-1-0-edge-parity-verified-and-production-soak.plan.md
---

# CLI edge-case parity, all-in-one TLS+SSH+LFS soak, and Claimed-to-Verified harmonization (P1–P4)

Version **1.0.0** (**Verified (Docker)** — authoritative receipt `.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json`, `in_docker: true`, `fd_delta: 0`, `overall: PASS`).

Normative specification closing the remaining practical CLI edge cases, proving single-process
all-in-one TLS + SSH + Smart HTTP + Web UI + LFS stability and bounded RSS/FD usage under soak,
harmonizing all Docker-receipted specs and matrices to **Verified (Docker)**, and adding
supply-chain SBOM verification to nightly CI.

Executable delivery plan: [[plan:root/20261129014000]].

---

## 1. Epics (P1–P4)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **P1** | Practical CLI edge-case parity: `bisect reset <commit>`, `bisect skip`, `bisect run` exit 125 (skip), `bisect start -- <pathspec>`, multi-good `bisect start`; `cherry-pick -m <parent-number>` (merge commit cherry-pick) + detached `HEAD` replay/cherry-pick; `lease inspect`/`list`/`expire --json` structured output | `crates/arks/src/cmd/{bisect,replay,lease}.rs`, `crates/arks/tests/p1_edge_parity_cli.rs` | **Verified (Docker)** |
| **P2** | All-in-one single-process `arks serve` Docker clean-room E2E (simultaneous TLS HTTPS + In-Process SSH + Web UI + LFS with stock `git 2.39.5`; fixed TLS+SSH repo path parsing in `server.rs`) and 128-request multi-client RSS/FD leak soak (`fd_before=5`, `fd_after=5`, `fd_delta=0`) | `crates/arks/src/cmd/server.rs`, `verify/scripts/run-v110-edge-parity-soak-cleanroom.sh`, `.spec/evidence/` | **Verified (Docker)** |
| **P3** | Spec & matrix `Claimed` → `Verified (Docker)` harmonization: promoted `v0-2-0`–`v0-9-0` SoT headers (all backed by existing Docker receipts), promoted `verify/matrices/hub-gh-arks-e2e-matrix.csv` (171/171 v1 commands) to `Verified`, cleaned stale `Stay Partial` note in `verify/matrices/daemon-git-arks-e2e-matrix.csv` | `.spec/sot/v0-*.sot.md`, `verify/matrices/` | **Verified (Docker)** |
| **P4** | Supply-chain CycloneDX SBOM & zero-`gix`/zero-`celir` check + `hub` matrix `171/171 Verified` assertion + P1–P4 clean-room gate in `.github/workflows/nightly-cleanroom.yml`, plus `docs/completion.md` sync | `.github/workflows/nightly-cleanroom.yml`, `docs/completion.md` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Bisect parity:** `arks bisect reset <commit>` MUST check out `<commit>` and clear bisect state; `arks bisect skip` and `arks bisect run` exit code `125` MUST mark the current commit skipped and advance cleanly without aborting; `arks bisect start <bad> <good>... [-- <pathspec>...]` MUST accept multiple good commits and optional pathspecs.
2. **Merge cherry-pick & detached HEAD:** `arks cherry-pick -m <N> <merge-commit>` MUST diff `<merge-commit>` against its 1-indexed parent `<N>` and apply cleanly; detached `HEAD` cherry-pick/history edits MUST update `HEAD` directly when `HEAD` is detached.
3. **Structured lease JSON:** `arks lease inspect --json`, `arks lease list --json`, and `arks lease expire --json` MUST emit valid machine-readable JSON for multi-agent automation.
4. **All-in-one TLS+SSH+LFS + Soak:** A single `arks serve` process running HTTPS (TLS) + in-process SSH + Web UI + LFS MUST pass stock `git 2.39.5` clone/push + `git fsck --full --strict`, and 128 concurrent/repeated requests MUST finish with bounded open file descriptors (`fd_delta == 0`).
5. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`.**

---

## 3. Clean-Room Verification Evidence

- Receipt: `.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json`
- Summary: `.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/summary.txt`
- Venue: Docker `arks-verify-m1:0.1.0` (`in_docker: true`), stock `git version 2.39.5`, `rustc 1.99.1`, `fd_delta: 0`, `overall: PASS`.
