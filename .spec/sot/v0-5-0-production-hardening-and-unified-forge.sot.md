---
id: sot:root/v0-5-0-production-hardening-and-unified-forge
title: v0.5.0 production hardening, security, unified forge API, and CLI ergonomics (C1–C8)
status: active
created: 2026-11-28T18:10:00Z
updated: 2026-11-28T18:46:05Z
tags: [sot, v0-5-0, security, pbkdf2, csprng, csrf, rbac, webhooks, actions, archives, metrics, ssh, cli-ergonomics]
rel:
  depends_on:
    - sot:root/v0-4-0-enterprise-forge-and-ergonomics
    - sot:root/arks-self-host-server
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261128181000-v0-5-0-production-hardening-and-unified-forge.plan.md
---

# v0.5.0 production hardening, security, unified forge API, and CLI ergonomics (C1–C8)

Version **0.2.0** (**Verified (Docker)** — verified in `arks-verify-m1:0.1.0` clean-room image; receipt: `.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom/receipt.json`).

Normative specification closing all 32 P0–P3 security, self-host unification, operational hardening,
and developer ergonomics gaps discovered during post-v0.4.0 persona journey auditing, implemented
natively inside the single `arks` binary with zero stock `git`/`gh` subprocesses and zero external CDNs.

Executable delivery plan: [[plan:root/20261128181000]].

---

## 1. Epics (C1–C8)

| Epic | Wave | Scope (P0–P3 Items #1–#32) | Target crate(s) | Status |
|------|------|-----------------------------|-----------------|--------|
| **C1** | Wave 1 | Multi-repo root `POST /login` & `POST /logout` (#1), RBAC on `POST /new-repo` (#2), strict `admin`-only RBAC on `GET /admin` & role updates (#3) | `arks-server` | **Verified (Docker)** |
| **C2** | Wave 1 | OS CSPRNG tokens (`getrandom`) + salted PBKDF2-HMAC-SHA256 password hashing (#4), strict mandatory `_csrf` check for cookie sessions (#5), conditional `Secure` cookie flag on TLS/HTTPS (#18) | `arks-server` | **Verified (Docker)** |
| **C3** | Wave 2 | Real HTTP/HTTPS Webhook delivery with honest status recording (#6), unified GitHub-compatible `/repos/{o}/{r}/issues\|pulls\|releases` API on `:8080` sharing `ForgeStore` (#7), automatic `arks-forge/authorized_keys` SSH server wiring (#8), async background Actions runner with per-step timeout (#9) | `arks-server`, `arks` | **Verified (Docker)** |
| **C4** | Wave 3 | Auto-generated CSPRNG TOTP secret + `otpauth://` URI + inline SVG QR + recovery codes & disable (#11), Issue/PR & comment edit/delete (#13), Actions `/settings/secrets` + `env:` + `working-directory:` + `needs:` (#14), HTTP max body limit + bounded workers + `/login` rate limiting (#15), `/healthz` + `/readyz` + `/metrics` (#16), `.tar.gz`/`.zip` source archives & `.patch`/`.diff` routes (#17) | `arks-server` | **Verified (Docker)** |
| **C5** | Wave 4 | Wire `should_use_color` (ANSI) & pager into `status`/`diff`/`log` (#10), self-hosted `arks auth login --hostname` RFC 8628 Device Flow auto-discovery (#12), `arks migrate --from-url` remote importer (#23), `arks doctor --fix` & `arks completion --install` (#26) | `arks`, `arks-hub` | **Verified (Docker)** |
| **C6** | Wave 5 | Repo settings (`/settings/repo` edit/archive/delete) (#19), user profile & password/session management (`/settings/profile`) (#20), PR Draft/reviewers/close-reopen/custom Squash message (#21), `/agents` interactive lease force-unlock (#22), SSH RSA/ECDSA key parsing & compatibility diagnostics (#24), separate append-only log storage (`logs/`, `audit.jsonl`) (#25) | `arks-server` | **Verified (Docker)** |
| **C7** | Wave 5 | Actions live log polling & Re-run (#27), emoji reactions & Markdown preview (#28), keyboard shortcuts & responsive mobile CSS (#29), Atom feeds & OpenGraph meta tags (#30), Audit Log filtering & CSV/JSONL export (#31), graceful shutdown draining in-flight requests (#32) | `arks-server` | **Verified (Docker)** |
| **C8** | Wave 6 | Authoritative Docker clean-room verification gate (`verify/scripts/run-v050-hardening-cleanroom.sh`) & `.spec/evidence/` receipt | `verify/`, `.spec/evidence/` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Single binary & zero external CDN:** All Web UI assets (including inline SVG QR codes and keyboard shortcut JS) remain compile-time embedded under strict `CSP: default-src 'self'; script-src 'self'`.
2. **Zero stock `git`/`gh` subprocesses** on product paths; zero `gix` or `celir` dependencies.
3. **Cryptographic hygiene:** Session, PAT, CSRF, and device-code tokens MUST be generated from OS CSPRNG (`getrandom`). New password hashes MUST use random 16-byte salt + PBKDF2-HMAC-SHA256 (100,000 iterations), with backwards-compatible verification of legacy `arks-pw-v1` hashes.
4. **Mandatory CSRF & strict Admin RBAC:** Cookie-authenticated POST requests MUST include a valid `_csrf` token (omitting `_csrf` returns `403`). `/admin` and `/admin/users/*/role` MUST require `role == "admin"` when user accounts exist.
5. **No release cut without explicit owner authorization.**
