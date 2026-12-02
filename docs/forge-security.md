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
| **Password hashing** | Salted **600,000-iteration PBKDF2-HMAC-SHA256** (`ring`, transparent upgrade rehash on login from legacy 100k hashes), minimum 8-character passwords |
| **Session tokens** | **192-bit OS CSPRNG** tokens stored as SHA-256 hashes, `__Host-arks_session` (`Secure; HttpOnly; SameSite=Lax; Path=/`) over HTTPS/trusted proxy, 12-hour idle sliding + 7-day absolute expiry |
| **Two-factor auth (2FA)** | RFC 4226 / RFC 6238 **TOTP** with inline SVG QR enrollment and one-time recovery codes; accounts with TOTP enabled reject raw password HTTP Basic auth (`401`, requiring a PAT) |
| **OAuth 2.1 & OIDC** | Minimal **OAuth 2.1 Authorization Server** (`/login/oauth/authorize`, `/login/oauth/access_token` with refresh rotation and family reuse revocation, `/oauth/revoke`, `/oauth/introspect`, RFC 8414 metadata), **OIDC Relying Party** (PKCE S256, `state`, `nonce`, JWKS), **OIDC Provider** (ES256 P-256 with `kid` rotation, `/.well-known/openid-configuration`, `/.well-known/jwks.json`, `/userinfo`), and **RFC 8628 Device Grant** (`/login/device`, `interval: 5`, HTTP 400 `slow_down`/`access_denied`/`expired_token`) |
| **Personal Access Tokens & Basic Auth** | Owner/admin-scoped PAT management with scopes (`repo:read`, `repo:write`, `admin`, `webhooks`), expiry, `last_used_at`, and RFC 6750 Bearer error headers across Smart HTTP Git, LFS, and REST API |
| **SSH keys & Deploy Keys** | OpenSSH `SHA256:` fingerprints, atomic `authorized_keys` sync (without role propagation), and per-repository Deploy Keys REST API (`/repos/{o}/{r}/keys`) |
| **Commit signature verification** | OpenSSH `sshsig` verification with a 4-state badge (`Verified`, `Signed (unverified)`, `Bad signature`, `Unsigned`); OpenPGP verification is planned as a follow-up and X.509/S/MIME is not planned |

**Identity non-goals / deferred:** **SAML 2.0** is not adopted (use an OIDC broker such as Keycloak); **LDAP**, **SCIM 2.0**, and **WebAuthn/Passkeys** are deferred to follow-up tracks. *(Note: OIDC RP/Provider, OAuth 2.1 AS, PBKDF2 600k, PAT scopes, `sshsig` verification, and 5-level per-repo RBAC ship on the `v1.0`/`v2.0` release lines and are covered by cross-OS CI and live host probes; Docker clean-room interop receipts for the new identity gates are pending.)*

## Defense-in-depth HTTP headers & CSRF

- **Mandatory CSRF & Origin checks:** State-changing Web UI requests (including multi-repo root actions, `/admin`, and OAuth device approvals) require valid `_csrf` tokens and matching `Origin` headers.
- **Security headers:** Centralized `Content-Security-Policy` (`default-src 'self'`, `object-src 'none'`, `base-uri 'none'`, `form-action 'self'`, `frame-ancestors 'none'`, `manifest-src 'self'`, `worker-src 'self'`), `Permissions-Policy`, `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Resource-Policy: same-origin`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: same-origin`, HTTPS `Strict-Transport-Security` (HSTS), and `/robots.txt` — excluded from Git Smart HTTP, LFS, and WebDAV wire paths.
- **Rate, Slowloris, body, and decompression limits:** Per-`(client IP, username)` rate limiting covering both Web UI form login and HTTP Basic auth (`429`), cumulative header-timeout Slowloris eviction (`ARKS_HTTP_HEADER_TIMEOUT_SECS`, `408 Request Timeout`), request body and **gzip decompression bomb caps** (`413 Payload Too Large`), plus lock-free CAS pre-spawn concurrency capping (`503 Service Unavailable` + `Retry-After: 1`). See [Stress & resilience](../resilience/) for cgroup-capped saturation receipts.

## Access control, visibility, and revocation

- **Registration, bootstrap & RBAC controls:** Lock down self-registration with `ARKS_DISABLE_REGISTRATION=1`, enforce strict first-admin setup with `ARKS_STRICT_BOOTSTRAP=1`, and configure the default role via `ARKS_DEFAULT_REGISTER_ROLE`. Role changes enforce a last-admin guard (`409`) and reject unknown roles (`400`). Per-repository 5-level RBAC (`read`, `triage`, `write`, `maintain`, `admin`) and teams complement global admin controls.
- **Private repository visibility (`401`):** Repositories marked `private` are hidden from unauthenticated root `/` listings and cross-repo `/search`, emit `X-Robots-Tag: noindex, nofollow`, and return `401` across Smart HTTP, LFS, Web UI GET routes, `/repos/*`, and `/api/v1/*`.
- **Archived repository read-only enforcement (`403`):** Archived repositories block `git-receive-pack` (both HTTP and SSH), `PUT /info/lfs/*`, REST API writes, and Web UI POST mutations (except `/settings/repo` to unarchive).
- **Global session revocation:** Logging out via multi-repo root `POST /logout` immediately purges revoked `arks_gsess_*` sessions across all child repositories.

## Webhooks

- Outbound HTTP/HTTPS webhooks signed with **RFC 4231 HMAC-SHA256** (`X-Hub-Signature-256`) and **Standard Webhooks** headers (`webhook-id`, `webhook-timestamp`, `webhook-signature: v1,<b64>`) with SSRF protection, asynchronous persistent job queue delivery, exponential backoff retry, and `release` event dispatch (base HMAC/SSRF delivery clean-room verified in Docker; async job queue and Standard Webhooks headers covered by cross-OS CI).
- Configured per repository via Web UI settings or JSON CRUD REST API (`/repos/{o}/{r}/hooks`); never commit webhook secrets to the repository tree.

## Admin audit log, durability & supply chain (`/admin`)

- Strictly restricted to `admin` role users, with **CSV** and **JSONL** exports bounded by `ARKS_AUDIT_MAX_ENTRIES`, optional **RFC 5424 syslog** forwarding, and auth audit events (login, logout, PAT creation/revocation, device approval, SSH keys) recording client IP and User-Agent.
- Tamper-evident SHA-256 hash-chained audit log with live chain verification (`GET /admin/audit/verify`).
- **Atomic durability & zero production unwraps:** All 68 Web UI write paths run through per-repo mutex `ForgeStoreTx` atomic transactions (`atomic_write_file`, Windows-safe retry) with zero production `.unwrap()` calls in `arks-server/src/web_ui/`; lease, loose-object, LFS upload, credential wallet, and migration paths use unique sibling `.tmp` atomic writes verified under 32-thread contention ([Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)).
- **CVE-zero supply chain & provenance:** Clean-room verified at `0/135` OSV.dev RustSec/CVE advisories on `v1.3.0` (`0/140` in `v1.3.2`+ after un-yanking `sha2 v0.11.3`), guarded across all active release lines (`main`, `v1.0`, `v2.0`) by nightly OSV-Scanner and CycloneDX SBOM CI, weekly multi-branch **Upstream Tech Radar** (`upstream-radar.yml` OSV + `--locked` MSRV), daily **Branch Parity Audit** (`branch-parity-audit.yml`), multi-branch Dependabot schedules, and coordinated cross-line remediation ([`SECURITY.md`](https://github.com/modootoday/arks/blob/main/SECURITY.md)), with CycloneDX 1.5 SBOMs (`arks-<tag>-cyclonedx.sbom.json`) and GitHub Artifact Attestations (`actions/attest-build-provenance`) attached to every release archive and multi-arch GHCR container ([atomic store receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json) · [CVE-zero receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129034500-v1-3-0-cve-security-durability/receipt.json) · [OAuth device auth receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/receipt.json)).

## Next

[Forge Web UI](../forge-web-ui/) [REST API reference](../rest-api/) [Operations & deploy](../operations/) [Ports](../ports/) [Self-host](../self-host/)
