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
| **OAuth Device Flow** | Self-hosted **RFC 8628** flow (`/login/device`) for `arks auth login --web`. Approval requires login (`401`), CSRF (`403`), and binds the signed-in actor. |
| **Personal Access Tokens & Basic Auth** | Unified across Smart HTTP Git, LFS, and REST API endpoints |
| **SSH keys** | Automatically wired `authorized_keys` management with crash-safe atomic writes for multi-repo SSH access |

## Defense-in-depth HTTP headers & CSRF

- **Mandatory CSRF & Origin checks:** State-changing Web UI forms (including root actions, `/admin`, and device approvals) verify `_csrf` tokens and matching `Origin` headers.
- **Security headers:** The server sets `X-Frame-Options: DENY`, `Referrer-Policy: same-origin`, strict CSP (`script-src 'none'` on SSR HTML), HTTPS HSTS, and `/robots.txt`.
- **Rate, Slowloris, and body caps:** Root `POST /login` enforces rate limits (`429`). Slowloris checks (`ARKS_HTTP_HEADER_TIMEOUT_SECS`) evict slow headers (`408`). Request and gzip bomb caps return `413`, and lock-free pre-spawn caps return `503` with `Retry-After: 1`. See [Stress & resilience](../resilience/).

## Access control, visibility, and revocation

- **Registration & roles:** Disable self-signup with `ARKS_DISABLE_REGISTRATION=1` and set new-user roles via `ARKS_DEFAULT_REGISTER_ROLE`. Only `admin` users can delete repos.
- **Private repo visibility (`401`):** Private repos stay hidden from root `/` and `/search`. Unauthenticated Smart HTTP, LFS, Web UI, `/repos/*`, and `/api/v1/*` requests return `401`.
- **Archived repo read-only locks (`403`):** Archived repos block HTTP/SSH `git-receive-pack`, LFS `PUT`, REST writes, and Web UI posts (except unarchive in `/settings/repo`).
- **Global session revocation:** Root `POST /logout` immediately revokes `arks_gsess_*` sessions across every child repo.

## Webhooks

- Outbound HTTP/HTTPS webhooks sign payloads with **RFC 4231 HMAC-SHA256** (`X-Hub-Signature-256`). Delivery includes SSRF guards and backoff retries.
- Configure secrets per repo in Web UI settings or the REST API. Never commit webhook secrets to Git.

## Admin audit log, durability & supply chain (`/admin`)

- Only `admin` users can view `/admin` or export **CSV** and **JSONL** logs bounded by `ARKS_AUDIT_MAX_ENTRIES`.
- Audit entries form a SHA-256 hash chain verified live via `GET /admin/audit/verify`.
- **Atomic writes & zero prod unwraps:** All 68 Web UI write paths use per-repo `ForgeStoreTx` locks with zero prod `.unwrap()` calls. Leases, loose objects, LFS uploads, credentials, and migrations use unique sibling `.tmp` atomic renames ([Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)).
- **CVE-zero supply chain & provenance:** Clean-room scans show **`0/140` OSV advisories** on `v2.0` (`dalek 3.0`, `rustls-pki-types`, `url >= 2.5.9`, zero GPL/`gix`/CELIR crates) and `0/135` on `v1.x`. Release archives and GHCR images ship with CycloneDX 1.5 SBOMs and build provenance.
- **Arks Kinetic parity:** All 21 Kinetic API routes and embedded `/graph`, `/stacks`, and `/agents/topology` views inherit RBAC, CSRF/Origin, private `401`, and archived `403` guards with `0` DAST findings ([UI security receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129175500-v200-g47-stacked-pr-and-ui-security/receipt.json) · [CVE-zero receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json)).

## Next

[Forge Web UI](../forge-web-ui/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [REST API reference](../rest-api/) [Operations & deploy](../operations/)
