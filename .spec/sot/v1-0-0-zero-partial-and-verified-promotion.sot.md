---
id: sot:root/v1-0-0-zero-partial-and-verified-promotion
title: Zero-Partial CLI promotion (164/164 Verified) and production Verified hardening (V1–V5)
status: active
created: 2026-11-29T00:25:00Z
updated: 2026-11-29T01:00:00Z
tags: [sot, verified, zero-partial, ssrf, audit-hash-chain, crash-consistency, dast, nightly-ci]
rel:
  depends_on:
    - sot:root/v0-9-0-round4-session-revocation-and-lfs-write-guard
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261129002500-v1-0-0-zero-partial-and-verified-promotion.plan.md
---

# Zero-Partial CLI promotion (164/164 Verified) and production Verified hardening (V1–V5)

Version **1.0.0** (**Verified (Docker)** — authoritative receipt `.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json`, `in_docker: true`, `cli_survey: 164/164 Verified, 0 Partial`, `overall: PASS`).

Normative specification driving `arks` to **zero `Partial` CLI survey rows (`164/164 Verified`)**
and elevating self-hosted server durability, security verification, and clean-room regression
automation to production **Verified (Docker)** standards.

Executable delivery plan: [[plan:root/20261129002500]].

---

## 1. Epics (V1–V5)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **V1** | Promote all 25 remaining `Partial` CLI survey commands to **Verified (Docker)** (`164/164 Verified`, `0 Partial`): pin-2.39.5 corpus comparison for `add--interactive`, `daemon`, `difftool--helper`, `help`, `http-backend`; clean-room behavioral + `git fsck` verification for 10 post-2.39.5 commands (`backfill`, `diff-pairs`, `format-rev`, `history`, `last-modified`, `refs`, `replay`, `repo`, `survey`, `url-parse`) and 10 native bridge/GUI/SMTP/credential/update commands (`askpass`, `askyesno`, `citool`, `credential-helper-selector`, `credential-manager`, `credential-wincred`, `gui`, `gui.tcl`, `send-email`, `update-git-for-windows`) | `verify/matrices/cli-git-help-matrix.csv`, `verify/scripts/`, `crates/arks/src/cmd/host_skew.rs` | **Verified (Docker)** |
| **V2** | Production durability & security hardening: atomic crash-consistent `ForgeStore::update`/`save` (`tmp` + `sync_all` + atomic `rename`); Webhook SSRF protection (reject metadata/RFC1918/link-local/ULA targets by default unless `ARKS_WEBHOOK_ALLOW_PRIVATE=1`) + 3-attempt bounded backoff retry; tamper-evident SHA-256 hash chain in `audit.jsonl` (`prev_hash`, `entry_hash`) + `GET /admin/audit/verify` endpoint | `arks-server` | **Verified (Docker)** |
| **V3** | Adversarial DAST, fuzz-resilience & security verification suite: XSS injection matrix, path traversal (`../`, `%2e%2e`, NUL), RBAC horizontal/vertical escalation, malformed Git/HTTP/SSH/Tar/Zip parser panic-freedom, SSRF block, audit hash-chain tamper detection | `arks-server`, `arks` | **Verified (Docker)** |
| **V4** | Backup/restore integrity (`git fsck --full --strict` + `ForgeStore` hash-chain), concurrent 24-thread zero-lost-update stress verification, and authoritative Docker clean-room gate (`verify/scripts/run-v100-zero-partial-verified-cleanroom.sh`) | `verify/`, `.spec/evidence/` | **Verified (Docker)** |
| **V5** | Automated nightly Docker clean-room regression workflow (`.github/workflows/nightly-cleanroom.yml`) and `docs/completion.md` + matrix promotion to **Verified (Docker)** (`0 Partial`) | `.github/workflows/`, `docs/completion.md`, `verify/matrices/` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Zero `Partial` CLI survey rows:** Every row in `verify/matrices/cli-git-help-matrix.csv` MUST be `Verified` with an authoritative Docker clean-room receipt (`arks-verify-m1:0.1.0`, `in_docker: true`).
2. **Crash-consistent atomic persistence:** `ForgeStore::save` and `ForgeStore::update` MUST write to a unique sibling temporary file, flush (`sync_all`), and atomically rename over `forge.json`.
3. **SSRF-safe webhooks by default:** Outbound webhook delivery MUST reject private/metadata/link-local IP targets unless explicitly opted in via `ARKS_WEBHOOK_ALLOW_PRIVATE=1` for local development/testing.
4. **Tamper-evident audit log:** Every `audit.jsonl` line MUST carry `prev_hash` and `entry_hash = sha256(prev_hash || canonical_payload)`, verifiable via `GET /admin/audit/verify` (admin-RBAC gated).
5. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`.**

---

## 3. Clean-Room Verification Evidence

- Receipt: `.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json`
- Summary: `.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/summary.txt`
- Venue: Docker `arks-verify-m1:0.1.0` (`in_docker: true`), stock `git version 2.39.5`, `rustc 1.99.1`, `overall: PASS`.
