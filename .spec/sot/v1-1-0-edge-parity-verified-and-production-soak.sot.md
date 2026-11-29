---
id: sot:root/v1-1-0-edge-parity-verified-and-production-soak
title: CLI edge-case parity, all-in-one TLS+SSH+LFS soak, and Claimed-to-Verified harmonization (P1–P4)
status: active
created: 2026-11-29T01:40:00Z
updated: 2026-11-29T01:40:00Z
tags: [sot, verified, bisect, cherry-pick, lease, soak, tls, ssh, sbom]
rel:
  depends_on:
    - sot:root/v1-0-0-zero-partial-and-verified-promotion
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261129014000-v1-1-0-edge-parity-verified-and-production-soak.plan.md
---

# CLI edge-case parity, all-in-one TLS+SSH+LFS soak, and Claimed-to-Verified harmonization (P1–P4)

Version **0.1.0** (**Design** — not Claimed/Verified until implementation + 3-OS CI + Docker clean-room receipts land).

Normative specification closing the remaining practical CLI edge cases, proving single-process
all-in-one TLS + SSH + Smart HTTP + Web UI + LFS stability and bounded RSS/FD usage under soak,
harmonizing all Docker-receipted specs and matrices to **Verified (Docker)**, and adding
supply-chain SBOM verification to nightly CI.

Executable delivery plan: [[plan:root/20261129014000]].

---

## 1. Epics (P1–P4)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **P1** | Practical CLI edge-case parity: `bisect reset <commit>`, `bisect skip`, `bisect run` exit 125 (skip), `bisect start -- <pathspec>`, multi-good `bisect start`; `cherry-pick -m <parent-number>` (merge commit cherry-pick) + detached `HEAD` replay/cherry-pick; `lease inspect`/`list`/`expire --json` structured output | `crates/arks/src/cmd/{bisect,replay,lease}.rs` | **Design** |
| **P2** | All-in-one single-process `arks serve` Docker clean-room E2E (simultaneous TLS HTTPS + In-Process SSH + Web UI + LFS + Webhook with stock `git 2.39.5`) and 120+ request multi-client RSS/FD leak soak verification | `verify/scripts/run-v110-edge-parity-soak-cleanroom.sh`, `.spec/evidence/` | **Design** |
| **P3** | Spec & matrix `Claimed` → `Verified (Docker)` harmonization: promote `v0-2-0`–`v0-9-0` SoT headers (all backed by existing Docker receipts), promote `verify/matrices/hub-gh-arks-e2e-matrix.csv` (171/171 v1 commands) to `Verified`, clean stale `Stay Partial` note in `verify/matrices/daemon-git-arks-e2e-matrix.csv` | `.spec/sot/v0-*.sot.md`, `verify/matrices/` | **Design** |
| **P4** | Supply-chain SBOM & license/dependency inventory check + `hub` matrix `Verified` assertion in `.github/workflows/nightly-cleanroom.yml`, plus `docs/completion.md` sync | `.github/workflows/nightly-cleanroom.yml`, `docs/completion.md` | **Design** |

---

## 2. Normative Requirements

1. **Bisect parity:** `arks bisect reset <commit>` MUST check out `<commit>` and clear bisect state; `arks bisect skip` and `arks bisect run` exit code `125` MUST mark the current commit skipped and advance cleanly without aborting; `arks bisect start <bad> <good>... [-- <pathspec>...]` MUST accept multiple good commits and optional pathspecs.
2. **Merge cherry-pick & detached HEAD:** `arks cherry-pick -m <N> <merge-commit>` MUST diff `<merge-commit>` against its 1-indexed parent `<N>` and apply cleanly; detached `HEAD` cherry-pick/history edits MUST update `HEAD` directly when `HEAD` is detached.
3. **Structured lease JSON:** `arks lease inspect --json`, `arks lease list --json`, and `arks lease expire --json` MUST emit valid machine-readable JSON for multi-agent automation.
4. **All-in-one TLS+SSH+LFS + Soak:** A single `arks serve` process running HTTPS (TLS) + in-process SSH + Web UI + LFS MUST pass stock `git 2.39.5` clone/push + `git fsck --full --strict`, and 120+ concurrent/repeated requests MUST finish with bounded open file descriptors (no FD leak).
5. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`.**
