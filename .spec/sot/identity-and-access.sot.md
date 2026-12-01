---
id: sot:root/identity-and-access
title: arks serve identity, authentication, and access control standards baseline
status: active
created: 2026-12-01T05:40:00Z
updated: 2026-12-01T05:40:00Z
tags: [identity, auth, oauth, oidc, pat, 2fa, session, rbac, ssh, audit, serve, dual-line]
verify: manual
rel:
  depends_on:
    - sot:root/arks-self-host-server
    - sot:root/arks-server
    - sot:root/arks-web-ui-core-framework
    - sot:root/v1-4-0-oauth-device-auth-and-ci-node24
    - sot:root/credential-helper-askpass
    - sot:root/product-verification-clean-room
  governs:
    - crates/arks-server/src/web_ui/auth_api.rs
    - crates/arks-server/src/web_ui/admin_2fa.rs
    - crates/arks-server/src/web_ui/store.rs
    - crates/arks-server/src/ssh_serve.rs
---

# arks serve identity, authentication, and access control standards baseline

Version **0.1.0**. Normative identity and access contract for `arks serve` (Web UI, REST,
Git Smart HTTP, Git LFS, in-process SSH) on both the `v1.0` and `v2.0` release lines.
Lockstep unless a row says `v2.0 only`. This SoT records target behavior; each row carries an
honesty status. Nothing here is Claimed or Verified until a Docker clean-room receipt exists
per [[sot:root/product-verification-clean-room]].

## 1. Scope and non-goals

In scope: local accounts, personal access tokens (PATs), sessions, CSRF, TOTP two-factor
authentication, the OAuth 2.0 device grant, a minimal OAuth 2.1 authorization server, an OIDC
relying party, an optional OIDC provider, SSH key authentication, deploy keys, commit
signature display, RBAC, and the security audit log.

Non-goals (recorded decisions):

| Standard | Decision | Rationale |
|---|---|---|
| SAML 2.0 | **Not adopted** | XML-DSig plus Exclusive XML Canonicalization would have to be written in-tree under the zero-new-crate policy; high risk. Operators federate SAML IdPs through an OIDC broker (for example Keycloak) and use the OIDC relying party (§6). |
| LDAP bind | **Deferred-with-owner** | Needs an in-tree BER client (~1–2k lines). Not built in this program. |
| RFC 7591 dynamic client registration | **Not adopted** | Static client registration (§7) is sufficient for self-hosting. |
| JWT access tokens (RFC 9068) | **Not adopted** | Access tokens stay opaque; only OIDC `id_token` is a JWS. |
| X.509 / S/MIME commit signature verification | **Not planned** | No in-tree CMS parser. |

## 2. Primary sources

- RFC 6238 TOTP — https://www.rfc-editor.org/rfc/rfc6238 (§4, §5.2 replay)
- RFC 4226 HOTP — https://www.rfc-editor.org/rfc/rfc4226
- RFC 6750 Bearer token usage — https://www.rfc-editor.org/rfc/rfc6750 (§3, §3.1 error codes)
- RFC 6265bis cookies — https://datatracker.ietf.org/doc/draft-ietf-httpbis-rfc6265bis/ (§4.1.3 cookie name prefixes)
- RFC 7636 PKCE — https://www.rfc-editor.org/rfc/rfc7636 (§4.2 S256)
- RFC 8628 device authorization grant — https://www.rfc-editor.org/rfc/rfc8628 (§3.2, §3.4, §3.5, §6.1)
- RFC 7009 token revocation — https://www.rfc-editor.org/rfc/rfc7009
- RFC 7662 token introspection — https://www.rfc-editor.org/rfc/rfc7662
- RFC 8414 authorization server metadata — https://www.rfc-editor.org/rfc/rfc8414
- RFC 9700 OAuth 2.0 security best current practice — https://www.rfc-editor.org/rfc/rfc9700 (§2.1 redirect URI exact match, §2.1.1 PKCE, §2.2.2 refresh rotation)
- OAuth 2.1 draft — https://datatracker.ietf.org/doc/draft-ietf-oauth-v2-1/
- OpenID Connect Core 1.0 — https://openid.net/specs/openid-connect-core-1_0.html (§2 ID token, §3.1.3.7 validation, §15.1 nonce)
- OpenID Connect Discovery 1.0 — https://openid.net/specs/openid-connect-discovery-1_0.html (§3, §4)
- RFC 7517 JWK / RFC 7518 JWA (ES256) — https://www.rfc-editor.org/rfc/rfc7517, https://www.rfc-editor.org/rfc/rfc7518 (§3.4)
- NIST SP 800-63B — https://pages.nist.gov/800-63-3/sp800-63b.html (§5.1.1.2 memorized secrets)
- OWASP Password Storage Cheat Sheet (PBKDF2-HMAC-SHA256 iteration guidance)
- OpenSSH PROTOCOL.sshsig — https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.sshsig
- OpenSSH key fingerprint format (SHA256 base64) — ssh-keygen(1)

## 3. Hard constraints

- Zero new external crates. Cryptography uses crates already in the workspace graph: `ring`
  (PBKDF2, HMAC, ECDSA P-256 sign/verify, RSA verify, Ed25519, CSPRNG), `ed25519-dalek`,
  `crypto_secretbox`, `sha2`, `sha1`, `subtle`, `base64`, `ureq` (outbound IdP calls), `rustls`.
- `#![forbid(unsafe_code)]` in `arks-server`; MSRV 1.88.
- No `git` / `gh` subprocess on any auth path.
- Fail closed: unknown token kinds, unknown scopes, malformed credentials, and corrupt stores
  deny access.
- Secrets at rest are hashed (tokens, sessions, recovery codes, device codes) or encrypted
  with a server key (TOTP secrets, Actions secrets) — never stored in plaintext once the
  E3 migration lands.

## 4. Requirements matrix

Status legend: **Implemented** (code + tests on both lines), **Partial**, **Missing**,
**Not adopted**, **Deferred-with-owner**.

### 4.1 Hotfix baseline (H0)

| ID | Requirement | Status |
|---|---|---|
| IA-H0-1 | Web UI must not label a commit "Verified" unless the signature is cryptographically verified. Presence-only display uses "Signed (unverified)". | Implemented (H0, v1.0 PR #339) |
| IA-H0-2 | PAT listing and revocation are limited to the token owner or an `admin`; zero-user bootstrap mode excepted. PAT create/revoke are written to the audit log. | Implemented (H0, v1.0 PR #339) |
| IA-H0-3 | An account with TOTP enabled must not authenticate with its password over HTTP Basic (Git, REST); a PAT is required. | Implemented (H0, v1.0 PR #339) |
| IA-H0-4 | Role changes reject unknown role values (400) and refuse to demote the last `admin` (409). | Implemented (H0, v1.0 PR #339) |
| IA-H0-5 | Merging per-repository users into the multi-repo global auth store never escalates a role: unknown users are imported as `reader` once the global store has any user. | Implemented (H0, v1.0 PR #339) |

### 4.2 Two-factor authentication

| ID | Requirement | Status |
|---|---|---|
| IA-2FA-1 | TOTP per RFC 6238 (SHA-1, 30 s, 6 digits, ±1 step) with RFC 4226/6238 known-answer tests. | Implemented |
| IA-2FA-2 | Replay protection: persist the last accepted time step per user; reject a code whose step ≤ last accepted (RFC 6238 §5.2). | Missing |
| IA-2FA-3 | Disabling 2FA requires the current password or a valid TOTP code. | Missing |
| IA-2FA-4 | Recovery codes: 10 codes of ≥80 bits (base32), stored as SHA-256 hashes, single use. | Partial (8 × 32-bit, plaintext) |
| IA-2FA-5 | Store setting `require_2fa: bool`; users without 2FA are blocked from write operations when set. | Missing |
| IA-2FA-6 | TOTP secrets encrypted at rest with `crypto_secretbox` under a server key loaded from `ARKS_SECRET_KEY_FILE` (generated on first start, mode 0600). | Missing |

### 4.3 Personal access tokens and Bearer errors

| ID | Requirement | Status |
|---|---|---|
| IA-PAT-1 | 192-bit CSPRNG tokens, prefix `arks_pat_`, stored as SHA-256 hash, constant-time compare. | Implemented |
| IA-PAT-2 | `PatRecord` gains `scopes`, `expires_at`, `last_used_at` (`#[serde(default)]`). Legacy tokens map to scope set `{repo}` (full repository access) so existing clients keep working. | Missing |
| IA-PAT-3 | Scope vocabulary: `repo:read`, `repo:write`, `repo` (= read+write), `admin:repo`, `admin:org`, `hub:issues`, `hub:pulls`, `lfs`, `kinetic:write` (`v2.0` only). Unknown scopes are rejected at creation. | Missing |
| IA-PAT-4 | Each `AccessPolicy` maps to a required scope; insufficient scope → 403. | Missing |
| IA-PAT-5 | Bearer 401/403 responses carry `WWW-Authenticate: Bearer realm="arks", error="invalid_token"` or `error="insufficient_scope", scope="…"` (RFC 6750 §3.1). Basic challenges stay for Git clients. | Missing |
| IA-PAT-6 | Expired tokens fail as `invalid_token`; `last_used_at` updates at most once per minute per token. | Missing |

### 4.4 Device authorization grant (RFC 8628)

| ID | Requirement | Status |
|---|---|---|
| IA-DEV-1 | `POST /login/device/code` and `POST /login/device/token` exist with a browser approval page. | Implemented |
| IA-DEV-2 | Token endpoint validates `grant_type=urn:ietf:params:oauth:grant-type:device_code` and a registered `client_id`. | Missing |
| IA-DEV-3 | `authorization_pending`, `slow_down`, `access_denied`, `expired_token` return **HTTP 400** with JSON `error` (RFC 8628 §3.5). | Partial (pending returns 200) |
| IA-DEV-4 | `interval` default 5; `slow_down` adds 5 s; `verification_uri_complete` provided. | Missing |
| IA-DEV-5 | `user_code` = 8 characters from the base-20 alphabet `BCDFGHJKLMNPQRSTVWXZ`, displayed `XXXX-XXXX` (RFC 8628 §6.1). Approval attempts are rate-limited. | Missing |
| IA-DEV-6 | Device codes stored hashed; constant-time comparison; issued token honors the requested `scope`. | Missing |

### 4.5 Sessions, passwords, and rate limits

| ID | Requirement | Status |
|---|---|---|
| IA-SES-1 | Session cookie `HttpOnly; SameSite=Lax; Path=/`. | Implemented |
| IA-SES-2 | Cookie name `__Host-arks_session` with `Secure` whenever the effective scheme is HTTPS (TLS or a trusted proxy per the serve-operations SoT); legacy `arks_session` accepted for one release for migration. | Missing |
| IA-SES-3 | Session tokens stored as SHA-256 hashes. | Missing |
| IA-SES-4 | Idle timeout 12 h (sliding) plus absolute cap 7 d. | Partial (absolute only) |
| IA-SES-5 | Password change revokes all other sessions; an opt-in checkbox also revokes PATs. | Missing |
| IA-SES-6 | CSRF synchronizer token plus `Sec-Fetch-Site` / `Origin` checks. | Implemented |
| IA-PW-1 | PBKDF2-HMAC-SHA256 with **600,000** iterations via `ring::pbkdf2`, 16-byte salt; hashes with fewer iterations or the legacy `arks-pw-v1` format are rehashed on successful login. | Partial (100k, no rehash) |
| IA-PW-2 | Minimum password length 8 (NIST SP 800-63B §5.1.1.2); optional offline breached-password list; no network lookups. | Partial (min 4) |
| IA-RL-1 | Failed-auth limiter keyed by (client IP, username), covering form login and HTTP Basic, with `429` + `Retry-After`. Client IP comes from the trusted-proxy resolution in the serve-operations SoT. | Partial (username, form only) |

### 4.6 SSH keys, deploy keys, and commit signatures

| ID | Requirement | Status |
|---|---|---|
| IA-SSH-1 | Key types accepted by the Web UI equal key types the in-process SSH server can verify. | Partial (UI accepts more than server verifies) |
| IA-SSH-2 | Server verifies `ssh-ed25519`, `rsa-sha2-256`, `rsa-sha2-512`, `ecdsa-sha2-nistp256`, `ecdsa-sha2-nistp384` via `ring` / `ed25519-dalek`. `sk-*` keys are rejected until FIDO parsing exists. | Partial (ed25519 only) |
| IA-SSH-3 | Web UI shows `SHA256:<base64>` fingerprints. | Missing |
| IA-SSH-4 | Deploy keys: per-repository `DeployKey { id, title, key, read_only, created_at }`, authorized only for their repository; write requires `read_only = false`. | Missing |
| IA-SIG-1 | SSH signature (`sshsig`, namespace `git`) verification against registered user keys; badge states `Verified`, `Unverified (unknown key)`, `Bad signature`, `Unsigned`. | Missing |
| IA-SIG-2 | OpenPGP signature verification. | Missing (stretch) |

### 4.7 Federation and authorization server

| ID | Requirement | Status |
|---|---|---|
| IA-RP-1 | OIDC relying party: `GET /login/oidc/{provider}` (authorization code, PKCE S256, `state`, `nonce`) and `GET /login/oidc/{provider}/callback`. Discovery and JWKS fetched with `ureq` and cached; `id_token` verified (RS256, ES256, EdDSA) including `iss`, `aud`, `exp`, `iat`, `nonce`. | Missing |
| IA-RP-2 | `UserAccount.external_ids: Vec<{issuer, subject}>`; just-in-time provisioning configurable; optional allowed email domains. | Missing |
| IA-AS-1 | `GET/POST /login/oauth/authorize`: authorization code with mandatory PKCE S256, exact `redirect_uri` match, mandatory `state`, consent screen. | Missing |
| IA-AS-2 | `POST /login/oauth/access_token`: `authorization_code`, `refresh_token` (rotation with reuse detection that revokes the family), `urn:ietf:params:oauth:grant-type:device_code`. | Missing |
| IA-AS-3 | `POST /oauth/revoke` (RFC 7009) and `POST /oauth/introspect` (RFC 7662, caller must authenticate). | Missing |
| IA-AS-4 | `GET /.well-known/oauth-authorization-server` (RFC 8414). | Missing |
| IA-AS-5 | Static clients `OAuthClient { client_id, secret_hash, redirect_uris, public, scopes }` managed by admins. Access tokens are opaque and share the PAT store with `kind = oauth`. | Missing |
| IA-OP-1 | OIDC provider: `openid` scope, ES256-signed `id_token` with `kid`, `/.well-known/openid-configuration`, `/.well-known/jwks.json`, `/userinfo`; signing keys rotate with an overlap window. | Missing |
| IA-SCIM-1 | SCIM 2.0 (RFC 7643/7644) Users resource. | Missing (stretch) |
| IA-WAN-1 | WebAuthn Level 3 passkeys with an in-tree minimal CBOR/COSE decoder. | Missing (stretch) |

### 4.8 Authorization and audit

| ID | Requirement | Status |
|---|---|---|
| IA-RBAC-1 | Repository visibility (public/private) enforced on HTTP, SSH, REST. | Implemented |
| IA-RBAC-2 | Branch protection rules enforced at ref update. | Implemented |
| IA-RBAC-3 | Per-repository permission levels `read`, `triage`, `write`, `maintain`, `admin`; teams `{slug, members, repo_permissions}`. Global roles remain as defaults. | Missing |
| IA-RBAC-4 | Remove bootstrap-open: on first start with zero users, print a one-time setup token; until consumed, only loopback requests presenting it may create the first admin. | Missing |
| IA-AUD-1 | Hash-chained audit log. | Implemented |
| IA-AUD-2 | Audit events include `auth.login.success`, `auth.login.failure`, `auth.logout`, `pat.created`, `pat.revoked`, `device.approved`, `ssh_key.added`, `ssh_key.removed`, `oauth.client.*`, `role.updated`, `2fa.*`, with client IP and user agent. | Partial |

## 5. Verification

- Unit tests per requirement (known-answer vectors for TOTP, PBKDF2, PKCE S256, ES256).
- Integration tests in `crates/arks/tests/` drive live `arks serve` over loopback.
- Interop gate candidates (recorded as **Open** in [[sot:root/interop-test-matrix]] until a
  clean-room receipt exists): RFC 8628 device-grant conformance, OIDC RP against a containerized
  IdP, OAuth AS authorization-code + PKCE round trip.

## 6. Dual-line rule

All rows apply to `v1.0` and `v2.0` except `kinetic:write` (scope only exists on `v2.0`). The
`v1.0` pull request lands first; the `v2.0` companion follows with the same behavior.
