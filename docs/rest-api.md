---
title: REST API reference
description: GitHub-compatible /repos/* and arks-native /api/v1/* REST endpoints served by arks serve
nav_order: 62
sections:
  - auth
  - github-compat
  - native
  - errors
  - {c: cta, name: next}
---

# REST API reference

`arks serve` exposes both a **GitHub-compatible REST surface** (`/repos/{owner}/{repo}/*`) for seamless `arks pr` / `arks issue` / `arks api` integration and **arks-native endpoints** (`/api/v1/*`) for leases, OpenAPI discovery, and self-hosted forge automation.

`arks serve` answers on two listeners. The main listener (`--listen`, for example `127.0.0.1:8080`) serves the Web UI, Git, Git LFS, and every route below unless it is marked `‡`. Routes marked `‡` are served by the forge API listener (`--forge-listen`, default `127.0.0.1:3920`).

Machine-readable schema: [OpenAPI 3.1 specification (`/assets/data/openapi.json`)](../assets/data/openapi.json) — also served at runtime via `GET /api/v1/openapi.json` and exportable with `arks serve openapi`.

## Authentication

Pass a Personal Access Token (PAT) via `Authorization: Bearer <token>` or HTTP Basic auth, or invoke through the built-in `arks api` client. Bearer authentication failures return **RFC 6750** `WWW-Authenticate: Bearer` error details; accounts with TOTP 2FA enabled must use a PAT rather than a raw account password for Basic auth.

```bash
# Using curl:
curl -sS -H "Authorization: Bearer $ARKS_TOKEN" \
  http://127.0.0.1:8080/repos/acme/demo/issues

# Using arks api (pure-Rust --jq filtering built in):
arks api repos/acme/demo/issues --jq '.[].title'
```

## GitHub-compatible endpoints (`/repos/{owner}/{repo}/*`)

| Resource | Methods | Purpose |
|----------|---------|---------|
| `/repos/{o}/{r}/issues` | `GET`, `POST` | List or create issues |
| `/repos/{o}/{r}/issues/{n}` | `GET`, `PATCH` | Read or update issue state/title/body |
| `/repos/{o}/{r}/issues/{n}/comments` | `GET` `‡`, `POST` | List or post issue/PR comments |
| `/repos/{o}/{r}/pulls` | `GET`, `POST` | List or open pull requests |
| `/repos/{o}/{r}/pulls/{n}` `‡` | `GET`, `PATCH` | Read or update a pull request |
| `/repos/{o}/{r}/pulls/{n}/merge` `‡` | `PUT` | Merge a PR (honors branch protection & draft guard) |
| `/repos/{o}/{r}/releases` | `GET`, `POST` | List or publish releases with SHA-256 assets |
| `/repos/{o}/{r}/hooks` | `GET`, `POST`, `DELETE` | Manage repository webhooks (JSON CRUD) |
| `/repos/{o}/{r}/keys` | `GET`, `POST`, `DELETE` | Manage per-repository SSH deploy keys |
| `/repos/{o}/{r}/statuses/{sha}` `‡` | `GET`, `POST` | Read or post commit CI statuses |
| `/repos/{o}/{r}/rulesets` `‡` | `GET`, `POST` | List or create push/merge rulesets |
| `/repos/{o}/{r}/actions/runs` | `GET` | List local async Actions workflow runs |

## arks-native endpoints (`/api/v1/*` and ops)

| Endpoint | Methods | Purpose |
|----------|---------|---------|
| `/api/v1` | `GET` | JSON API discovery index |
| `/api/v1/openapi.json` | `GET` | Runtime OpenAPI 3.1.0 schema generated from the route table |
| `/.well-known/api-catalog` | `GET` | RFC 9727 API catalog (`application/linkset+json`) |
| `/api/v1/leases` | `GET`, `DELETE` | Inspect active multi-session revision leases or force-unlock a stale lease |
| `/info/lfs/objects/batch` | `POST` | Native Git LFS Batch API |
| `/info/lfs/objects/{oid}` | `GET`, `PUT` | Streaming SHA-256 LFS object transfer |
| `/info/lfs/verify` | `POST` | LFS upload verification callback |
| `/info/lfs/locks` | `GET`, `POST` | Native Git LFS Locking API (list, create, `/verify`, `/{id}/unlock`) |
| `/livez` · `/readyz` · `/healthz` | `GET` | Liveness and real store/shutdown readiness probes |
| `/metrics` | `GET` | Prometheus-format server metrics (loopback or token-gated) |

**GraphQL:** Not adopted; `arks serve` standardizes on REST + OpenAPI 3.1.

## Status codes and guardrails

API error responses use **RFC 9457** `application/problem+json` (retaining `message` and `documentation_url` extension fields for GitHub client compatibility), and unmatched API paths return JSON `404` rather than HTML fallthrough. List endpoints emit **RFC 8288** `Link` pagination headers and `X-Total-Count`; resource endpoints support strong `ETag`, `If-None-Match` (`304`), `If-Match` (`412`/`428`), `Idempotency-Key` replay protection, configurable CORS allowlists, and IETF `RateLimit-Policy` / `RateLimit` plus `X-RateLimit-*` headers. *(Note: the OpenAPI 3.1 generator, RFC 9457/8288/9110 standards, and LFS Locking endpoints ship on the `v1.0`/`v2.0` release lines and are covered by cross-OS CI and live host probes; Docker clean-room interop receipts are pending.)*

| Code | Meaning |
|------|---------|
| `401 Unauthorized` | Missing/invalid credentials, revoked global session, or unauthenticated access to a `private` repository |
| `403 Forbidden` | Insufficient RBAC role or PAT scope, CSRF failure, or write attempt against an **archived** repository |
| `412 Precondition Failed` | `If-Match` ETag mismatch on conditional mutation (`428` when required and omitted) |
| `413 Payload Too Large` | Request body or repository/LFS quota exceeded configured server limit |
| `429 Too Many Requests` | Rate limit triggered (returns `RateLimit` / `X-RateLimit-*` and `Retry-After`) |
| `503 Service Unavailable` | Server overload (concurrency cap reached) or graceful shutdown drain in progress |

## Next

[Forge Web UI](../forge-web-ui/) [Forge security & auth](../forge-security/) [Forge client](../arks-hub/) [Operations & deploy](../operations/)
