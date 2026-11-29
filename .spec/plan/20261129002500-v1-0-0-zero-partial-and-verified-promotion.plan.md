---
id: plan:root/20261129002500
title: Zero-Partial CLI promotion & production Verified hardening delivery plan (V1–V5)
status: archived
created: 2026-11-29T00:25:00Z
updated: 2026-11-29T01:08:00Z
tags: [plan, verified, zero-partial]
rel:
  implements:
    - sot:root/v1-0-0-zero-partial-and-verified-promotion
---

# Zero-Partial & Verified promotion delivery plan (V1–V5)

1. **Wave 0 (Spec-First) — DONE (PR #170):** Merged SoT [[sot:root/v1-0-0-zero-partial-and-verified-promotion]] and this plan first.
2. **Wave 1 (V2 + V3 Implementation & Adversarial Security/Durability Wiring) — DONE (PR #171):**
   - `crates/arks-server/src/web_ui/store.rs`: atomic crash-consistent `ForgeStore::update`/`save` (`tmp` + `sync_all` + `rename`).
   - `crates/arks-server/src/web_ui/forge_extras.rs`: Webhook SSRF IP filter (metadata/RFC1918/link-local/ULA blocked by default unless `ARKS_WEBHOOK_ALLOW_PRIVATE=1`) + 3-attempt bounded retry with backoff.
   - `crates/arks-server/src/web_ui/admin_2fa.rs` + `mod.rs`: tamper-evident SHA-256 hash chain in `audit.jsonl` + `verify_audit_chain` + admin-gated `GET /admin/audit/verify`.
   - Comprehensive DAST, XSS, path traversal, SSRF, and concurrency stress E2E suite in `serve_web_ui_cli.rs`.
3. **Wave 2 (V1 + V4 + V5 Authoritative Docker Clean-Room Gate, Zero-Partial Promotion & Nightly CI) — DONE (PR #174):**
   - Replaced remaining 4 `NotImplemented` stubs in `crates/arks/src/cmd/host_skew.rs` (`repo structure`, `history reword`, `diff-pairs`, `format-rev`) with native Rust implementations.
   - `verify/scripts/run-v100-zero-partial-verified-cleanroom.sh` verified all 25 remaining CLI `Partial` commands, V2/V3 security & durability suites, and live Docker stock `git 2.39.5` backup/restore + audit-chain interop.
   - Landed `.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/`, `.github/workflows/nightly-cleanroom.yml` (verified live GREEN on GitHub Actions run `46209131528`), SoT **Verified (Docker)** promotion, and `docs/completion.md`.
4. **Wave 3 (High-Intensity Verification Expansion — 185/185 Verified, Parser Fuzz-Resilience & 56-Thread Stress) — DONE:**
   - Added `crates/arks-server/tests/fuzz_resilience.rs` (4 suites: 512 Git object/patch/zlib fuzz inputs, 512 pkt-line/capability fuzz inputs, live malformed HTTP/Smart-Git/LFS/archive + 64 raw TCP frames, live malformed SSH wire + 32 raw TCP frames).
   - Upgraded concurrent multi-client stress test in `serve_web_ui_cli.rs` to **56 concurrent client threads** (exceeding 50+ SoT bar) with zero lost updates.
   - Completed all URL components (`user`, `password`, `port`) in `host_skew.rs` (`0 NotImplemented` remaining in `host_skew.rs`).
   - Verified all 21 remaining `Parity-candidate` core Git commands inside Docker `arks-verify-m1:0.1.0` against stock `git 2.39.5` and promoted `verify/matrices/cli-git-help-matrix.csv` to **185/185 `Verified`, `0 Partial`, `0 Parity-candidate`**.
   - Re-executed `verify/scripts/run-v100-zero-partial-verified-cleanroom.sh` in Docker `arks-verify-m1:0.1.0` (`overall: PASS`) and updated `.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json`.
