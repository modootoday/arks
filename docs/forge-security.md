---
title: Forge security & auth
description: Authentication, PBKDF2, TOTP 2FA, OAuth Device Flow, RBAC, CSRF, HSTS, private/archived guards, webhooks, and audit logs in arks serve
nav_order: 43
sections:
  - auth
  - headers
  - access
  - webhooks
  - audit
  - {c: cta, name: next}
---

# Forge security & auth

`arks serve` ships built-in authentication, transport headers, role-based access control (RBAC), and audit logging for self-hosted deployments.

> [!IMPORTANT]
> `arks serve` does **not** claim "WAN secure by default" without proper operations. Place a TLS-terminating reverse proxy (Caddy or nginx), firewall, and DNS layer in front of Internet-facing hosts. See [Operations & deploy](../operations/).

## Authentication and cryptography

![arks serve Defense-in-Depth Security Pipeline](../assets/diagrams/security-defense-layers.svg)

| Mechanism | Details |
|-----------|---------|
| **Password hashing** | Salted **100,000-iteration PBKDF2-HMAC-SHA256** |
| **Session tokens** | **192-bit OS CSPRNG** session IDs with `Secure` cookie attributes under HTTPS |
| **Two-factor auth (2FA)** | RFC 4226 / RFC 6238 **TOTP** with inline SVG QR enrollment and one-time recovery codes (supported on both single-repo and multi-repo root `/login`) |
| **OAuth Device Flow** | Self-hosted **RFC 8628** Device Authorization Grant (`/login/device`) usable from `arks auth login --web`; approval requires an authenticated session (`401`), valid cookie-session CSRF (`403`), and binds `approved_user` strictly to the authenticated actor to prevent impersonation |
| **Personal Access Tokens & Basic Auth** | Unified across Smart HTTP Git, LFS, and REST API endpoints |
| **SSH keys** | Automatically wired `authorized_keys` management with crash-safe atomic writes for multi-repo SSH access |

## Defense-in-depth HTTP headers & CSRF

- **Mandatory CSRF & Origin checks:** State-changing Web UI requests (including multi-repo root actions, `/admin`, and OAuth device approvals) require valid `_csrf` tokens and matching `Origin` headers.
- **Security headers:** Central `X-Frame-Options: DENY`, `Referrer-Policy: same-origin`, strict Content Security Policy (`script-src 'none'` on SSR HTML), HTTPS `Strict-Transport-Security` (HSTS), and `/robots.txt`.
- **Rate, Slowloris, body, and decompression limits:** Root `POST /login` rate limiting (`429`), cumulative header-timeout Slowloris eviction (`ARKS_HTTP_HEADER_TIMEOUT_SECS`, `408 Request Timeout`), request body and **gzip decompression bomb caps** (`413 Payload Too Large`), plus lock-free CAS pre-spawn concurrency capping (`503 Service Unavailable` + `Retry-After: 1`). See [Stress & resilience](../resilience/) for cgroup-capped saturation receipts.

## Access control, visibility, and revocation

- **Registration & role controls:** Lock down self-registration with `ARKS_DISABLE_REGISTRATION=1` and configure the default role for new accounts via `ARKS_DEFAULT_REGISTER_ROLE`. Repository deletion is restricted to `admin` role users.
- **Private repository visibility (`401`):** Repositories marked `private` are hidden from unauthenticated root `/` listings and cross-repo `/search`, and return `401` across Smart HTTP, LFS, Web UI GET routes, `/repos/*`, and `/api/v1/*`.
- **Archived repository read-only enforcement (`403`):** Archived repositories block `git-receive-pack` (both HTTP and SSH), `PUT /info/lfs/*`, REST API writes, and Web UI POST mutations (except `/settings/repo` to unarchive).
- **Global session revocation:** Logging out via multi-repo root `POST /logout` immediately purges revoked `arks_gsess_*` sessions across all child repositories.

## Webhooks

- Outbound HTTP/HTTPS webhooks signed with **RFC 4231 HMAC-SHA256** (`X-Hub-Signature-256`) with SSRF protection and exponential backoff retry (clean-room verified in Docker).
- Configured per repository via Web UI settings or REST API; never commit webhook secrets to the repository tree.

## Admin audit log, durability & supply chain (`/admin`)

- Strictly restricted to `admin` role users, with **CSV** and **JSONL** exports bounded by `ARKS_AUDIT_MAX_ENTRIES`.
- Tamper-evident SHA-256 hash-chained audit log with live chain verification (`GET /admin/audit/verify`).
- **Atomic durability & zero production unwraps:** All 68 Web UI write paths run through per-repo mutex `ForgeStoreTx` atomic transactions (`atomic_write_file`, Windows-safe retry) with zero production `.unwrap()` calls in `arks-server/src/web_ui/`; lease, loose-object, LFS upload, credential wallet, and migration paths use unique sibling `.tmp` atomic writes verified under 32-thread contention ([Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)).
- **CVE-zero supply chain & provenance:** Verified at **`0/140` OSV.dev RustSec/CVE advisories** on `v2.0` (`x25519-dalek` / `ed25519-dalek` `3.0`, `crypto_secretbox` + `salsa20` + `blake2`, `rustls-pki-types`, `url >= 2.5.9`, zero GPL/`gix`/CELIR crates) and `0/135` on `v1.x`, guarded by nightly OSV-Scanner and CycloneDX SBOM CI, with CycloneDX 1.5 SBOMs (`arks-<tag>-cyclonedx.sbom.json`) and GitHub Artifact Attestations (`actions/attest-build-provenance`) attached to every release archive and multi-arch GHCR container. All 21 Kinetic Mode API endpoints and embedded Zero-Node `/graph`·`/stacks`·`/agents/topology` views inherit RBAC, CSRF/Origin checks, private `401`, and archived `403` guards with `0` DAST findings ([post-v1.3.0 integrated receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) · [UI security receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129175500-v200-g47-stacked-pr-and-ui-security/receipt.json) · [CVE-zero receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json) · [OAuth device auth receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/receipt.json)).

## Next

[Forge Web UI](../forge-web-ui/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [REST API reference](../rest-api/) [Operations & deploy](../operations/) [Ports](../ports/) [Self-host](../self-host/)
