---
id: sot:root/v1-0-0-zero-partial-and-verified-promotion
title: Zero-Partial CLI promotion (164/164 Verified) and production Verified hardening (V1–V5)
status: active
created: 2026-11-29T00:25:00Z
updated: 2026-11-29T00:25:00Z
tags: [sot, verified, zero-partial, ssrf, audit-hash-chain, crash-consistency, dast, nightly-ci]
rel:
  depends_on:
    - sot:root/v0-9-0-round4-session-revocation-and-lfs-write-guard
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261129002500-v1-0-0-zero-partial-and-verified-promotion.plan.md
---

# Zero-Partial CLI promotion (164/164 Verified) and production Verified hardening (V1–V5)

Version **0.1.0** (**Design** — not Claimed/Verified until implementation + 3-OS CI + Docker clean-room receipts land).

Normative specification driving `arks` to **zero `Partial` CLI survey rows (`164/164 Verified`)**
and elevating self-hosted server durability, security verification, and clean-room regression
automation to production **Verified (Docker)** standards.

Executable delivery plan: [[plan:root/20261129002500]].

---

## 1. Epics (V1–V5)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **V1** | Promote all 25 remaining `Partial` CLI survey commands to **Verified (Docker)** (`164/164 Verified`, `0 Partial`): pin-2.39.5 corpus comparison for `add--interactive`, `daemon`, `difftool--helper`, `help`, `http-backend`; clean-room behavioral + `git fsck` verification for 10 post-2.39.5 commands (`backfill`, `diff-pairs`, `format-rev`, `history`, `last-modified`, `refs`, `replay`, `repo`, `survey`, `url-parse`) and 10 native bridge/GUI/SMTP/credential/update commands (`askpass`, `askyesno`, `citool`, `credential-helper-selector`, `credential-manager`, `credential-wincred`, `gui`, `gui.tcl`, `send-email`, `update-git-for-windows`) | `verify/matrices/cli-git-help-matrix.csv`, `verify/scripts/` | **Design** |
| **V2** | Production durability & security hardening: atomic crash-consistent `ForgeStore::save` (`tmp` + `sync_all` + atomic `rename`); Webhook SSRF protection (reject loopback/RFC1918/link-local/ULA targets by default unless `ARKS_WEBHOOK_ALLOW_PRIVATE=1`) + bounded exponential-backoff retry; tamper-evident SHA-256 hash chain in `audit.jsonl` (`prev_hash`, `entry_hash`) + `GET /admin/audit/verify` endpoint | `arks-server` | **Design** |
| **V3** | Adversarial DAST, fuzz-resilience & security verification suite: XSS injection matrix, path traversal (`../`, `%2e%2e`, NUL), RBAC horizontal/vertical escalation, malformed Git/HTTP/SSH/Tar/Zip parser panic-freedom, SSRF block, audit hash-chain tamper detection | `arks-server`, `arks` | **Design** |
| **V4** | Backup/restore integrity (`git fsck --full --strict` + `ForgeStore` hash-chain), concurrent 50+ multi-client stress/soak verification, and authoritative Docker clean-room gate (`verify/scripts/run-v100-zero-partial-verified-cleanroom.sh`) | `verify/`, `.spec/evidence/` | **Design** |
| **V5** | Automated nightly Docker clean-room regression workflow (`.github/workflows/nightly-cleanroom.yml`) and `docs/completion.md` + matrix promotion to **Verified (Docker)** (`0 Partial`) | `.github/workflows/`, `docs/completion.md`, `verify/matrices/` | **Design** |

---

## 2. Normative Requirements

1. **Zero `Partial` CLI survey rows:** Every row in `verify/matrices/cli-git-help-matrix.csv` MUST be `Verified` with an authoritative Docker clean-room receipt (`arks-verify-m1:0.1.0`, `in_docker: true`).
2. **Crash-consistent atomic persistence:** `ForgeStore::save` MUST write to a unique sibling temporary file, flush (`sync_all`), and atomically rename over `forge.json`.
3. **SSRF-safe webhooks by default:** Outbound webhook delivery MUST reject private/loopback/link-local IP targets unless explicitly opted in via `ARKS_WEBHOOK_ALLOW_PRIVATE=1` for local development/testing.
4. **Tamper-evident audit log:** Every `audit.jsonl` line MUST carry `prev_hash` and `entry_hash = sha256(prev_hash || canonical_payload)`, verifiable via `GET /admin/audit/verify` (admin-RBAC gated).
5. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`.**
