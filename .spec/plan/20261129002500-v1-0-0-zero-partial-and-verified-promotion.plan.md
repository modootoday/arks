---
id: plan:root/20261129002500
title: Zero-Partial CLI promotion & production Verified hardening delivery plan (V1–V5)
status: active
created: 2026-11-29T00:25:00Z
updated: 2026-11-29T00:25:00Z
tags: [plan, verified, zero-partial]
rel:
  implements:
    - sot:root/v1-0-0-zero-partial-and-verified-promotion
---

# Zero-Partial & Verified promotion delivery plan (V1–V5)

1. **Wave 0 (Spec-First):** Merge SoT [[sot:root/v1-0-0-zero-partial-and-verified-promotion]] and this plan first.
2. **Wave 1 (V2 + V3 Implementation & Adversarial Security/Durability Wiring):**
   - `crates/arks-server/src/web_ui/store.rs`: atomic crash-consistent `ForgeStore::save` (`tmp` + `sync_all` + `rename`).
   - `crates/arks-server/src/web_ui/forge_extras.rs`: Webhook SSRF IP filter (loopback/RFC1918/link-local/ULA blocked by default unless `ARKS_WEBHOOK_ALLOW_PRIVATE=1`) + bounded retry with backoff.
   - `crates/arks-server/src/web_ui/admin_2fa.rs` + `mod.rs`: tamper-evident SHA-256 hash chain in `audit.jsonl` + `verify_audit_chain` + admin-gated `GET /admin/audit/verify`.
   - Comprehensive DAST, parser fuzz-resilience, concurrency stress, and backup/restore tests in `arks-server` and `serve_web_ui_cli.rs`.
3. **Wave 2 (V1 + V4 + V5 Authoritative Docker Clean-Room Gate, Zero-Partial Promotion & Nightly CI):**
   - `verify/scripts/run-v100-zero-partial-verified-cleanroom.sh` verifying all 25 remaining CLI commands (164/164 Verified, 0 Partial), V2/V3 security & durability suites, and live Docker stock `git 2.39.5` backup/restore + audit-chain + SSRF interop.
   - Land receipt in `.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/`.
   - Update `verify/matrices/cli-git-help-matrix.csv` (0 Partial), `.github/workflows/nightly-cleanroom.yml`, SoT to **Verified (Docker)**, and `docs/completion.md`.
