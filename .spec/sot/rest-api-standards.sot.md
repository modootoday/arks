---
id: sot:root/rest-api-standards
title: arks serve REST API standards baseline (OpenAPI, errors, pagination, webhooks)
status: active
created: 2026-12-01T05:50:00Z
updated: 2026-12-01T05:50:00Z
tags: [api, rest, openapi, rfc9457, rfc8288, ratelimit, webhooks, serve, dual-line]
verify: manual
rel:
  depends_on:
    - sot:root/arks-server
    - sot:root/arks-self-host-server
    - sot:root/remote-host-compatibility-surface
    - sot:root/identity-and-access
    - sot:root/product-verification-clean-room
  governs:
    - crates/arks-server/src/web_ui/auth_api.rs
    - crates/arks-server/src/web
    - docs/assets/data/openapi.json
---

# arks serve REST API standards baseline

Version **0.1.0**. Normative contract for the JSON REST surfaces of `arks serve` on both the
`v1.0` and `v2.0` release lines. Lockstep unless a row says `v2.0 only`. Every row carries an
honesty status; nothing here is Claimed or Verified until a Docker clean-room receipt exists per
[[sot:root/product-verification-clean-room]]. Git Smart HTTP, Git LFS batch, and WebDAV wire
behavior are **out of scope** and must not change because of anything in this SoT.

## 1. Surfaces

| Surface | Listener | Owner crate | Notes |
|---|---|---|---|
| `serve` | `arks serve` HTTP listener (normative port per [[sot:root/arks-self-host-server]]) | `arks-server` | Web UI, `/api/v1/*`, unified REST |
| `forge` | `arks hub` forge listener (`:3920` demo default) | `arks-hub` | GitHub-class REST used by the forge client |
| `ops` | same listener as `serve` | `arks-server` | `/healthz`, `/livez`, `/readyz`, `/metrics` (see [[sot:root/serve-operations]]) |

Merging the `forge` surface into the `serve` listener is **out of scope** for this SoT version.

## 2. Primary sources

- OpenAPI Specification 3.1.0 — https://spec.openapis.org/oas/v3.1.0 (§4.8.1 `openapi`, §4.8.5 `servers`, §4.8.1 `webhooks`, §4.8.1 `jsonSchemaDialect`)
- RFC 9110 HTTP Semantics — https://www.rfc-editor.org/rfc/rfc9110 (§9.3.2 HEAD, §9.3.7 OPTIONS, §10.2.1 Allow, §13 conditional requests, §15.5.6 405, §15.5.13 412, §15.5.16 415)
- RFC 9457 Problem Details for HTTP APIs — https://www.rfc-editor.org/rfc/rfc9457 (§3, §3.1 members, §3.2 extensions)
- RFC 6585 Additional HTTP Status Codes — https://www.rfc-editor.org/rfc/rfc6585 (§3 428, §4 429)
- RFC 8288 Web Linking — https://www.rfc-editor.org/rfc/rfc8288 (§3 Link header)
- RFC 9116 security.txt — https://www.rfc-editor.org/rfc/rfc9116 (§2.5 Contact, §2.5.5 Expires)
- RFC 9727 api-catalog — https://www.rfc-editor.org/rfc/rfc9727 (§4 well-known URI)
- IETF draft RateLimit header fields — https://datatracker.ietf.org/doc/draft-ietf-httpapi-ratelimit-headers/
- IETF draft Idempotency-Key header — https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/
- Standard Webhooks specification — https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md
- GitHub REST conventions used for client compatibility (pagination `Link`, `X-RateLimit-*`, `X-Hub-Signature-256`) — https://docs.github.com/en/rest/using-the-rest-api/using-pagination-in-the-rest-api , https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api , https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries
- Fetch Standard CORS protocol — https://fetch.spec.whatwg.org/#http-cors-protocol

## 3. Requirements

### 3.1 OpenAPI single source (P-1)

| ID | Requirement | Status |
|---|---|---|
| RA-OAS-1 | One static route table (`ApiRouteDef { method, pattern, op_id, tag, summary, policy, scopes, surface, line }`) drives both dispatch and OpenAPI generation. `ApiRouteDef` lives in a lower crate already depended on by `arks-server` and `arks-hub`; if no such crate exists without a new dependency edge, the struct is duplicated in both crates with a parity test. | Missing |
| RA-OAS-2 | `GET /api/v1/openapi.json` serves the generated OpenAPI 3.1.0 document at runtime (`application/json`). | Missing |
| RA-OAS-3 | `arks serve openapi` prints the same document; a unit test asserts `docs/assets/data/openapi.json` equals the generated output byte-for-byte (drift gate). | Missing |
| RA-OAS-4 | `servers` is split per surface (`serve`, `forge`); each operation carries `x-arks-surface`. Operations that exist only on `forge` are not advertised on `serve`. | Missing (doc lists forge-only operations under `serve`) |
| RA-OAS-5 | Every route in the table answers with a status other than 404 for its documented method (every-route test). Unknown `/api/*` and `/repos/*` paths on `serve` return a JSON 404 problem, never HTML. | Missing |
| RA-OAS-6 | `jsonSchemaDialect` set to `https://spec.openapis.org/oas/3.1/dialect/base`; webhook payloads documented under the top-level `webhooks` member. | Missing |
| RA-OAS-7 | `v2.0 only`: Kinetic routes are registered with `line = V2Only`; the `v1.0` document contains zero Kinetic paths. | Missing |

### 3.2 Errors (P-2)

| ID | Requirement | Status |
|---|---|---|
| RA-ERR-1 | JSON errors use `Content-Type: application/problem+json` with `type`, `title`, `status`, `detail`, `instance` (RFC 9457 §3.1). | Missing |
| RA-ERR-2 | Extensions kept for GitHub-class client compatibility: `message` (equal to `detail`), `documentation_url`, and `errors[]` for 422 field errors (RFC 9457 §3.2). | Missing |
| RA-ERR-3 | `type` URIs use `https://arks.build/problems/<slug>`; unknown types use `about:blank`. | Missing |
| RA-ERR-4 | Malformed JSON → 400 (no silent default); non-JSON body on JSON routes → 415; wrong method → 405 with `Allow`; unknown → 404. | Missing |
| RA-ERR-5 | `v2.0 only`: the Kinetic `{"ok":false,"error":…}` dialect migrates to problem+json; `ok:false` is kept alongside during the transition window and removal is recorded in the Kinetic SoT. | Missing |

### 3.3 Pagination, conditional requests, rate limits (P-3, P-4, P-5)

| ID | Requirement | Status |
|---|---|---|
| RA-PAG-1 | List endpoints accept `page` and `per_page` (default 30, max 100) and emit `Link` with `rel="next"`, `"prev"`, `"first"`, `"last"` as applicable (RFC 8288 §3). | Missing (truncation only) |
| RA-PAG-2 | `v2.0 only`: Kinetic list endpoints (graph, fabric, attestations) use an opaque `cursor` with `Link rel="next"`. | Missing |
| RA-CND-1 | Single-resource GETs emit a strong `ETag` (first 16 bytes of SHA-256 over the canonical serialized record, hex). `If-None-Match` match → 304. | Missing |
| RA-CND-2 | PATCH and merge accept `If-Match`; mismatch → 412. When the server option `require_if_match` is on, a missing `If-Match` → 428 (RFC 6585 §3). | Missing |
| RA-RL-1 | Responses carry IETF `RateLimit-Policy` / `RateLimit` and GitHub-compatible `X-RateLimit-Limit`, `-Remaining`, `-Reset`, `-Used`, `-Resource`. Buckets keyed by (token or client IP) × resource class (`core`, `search`, `git`). | Missing (429/503 + `Retry-After` only) |
| RA-RL-2 | Exhaustion → 429 problem with `Retry-After`. The limiter is shared with the global limiter in [[sot:root/serve-operations]]. | Partial (login only) |

### 3.4 Webhooks (P-6)

| ID | Requirement | Status |
|---|---|---|
| RA-WH-1 | Deliveries run asynchronously on the persistent job runner ([[sot:root/serve-operations]] SO-JOB-*), never on the request thread. Exponential backoff up to 8 attempts within 24 h; a hook is disabled after permanent failure and an audit event is written. | Missing (synchronous, 0/50/150 ms) |
| RA-WH-2 | Headers: existing `X-Arks-Event` and `X-Arks-Signature-256`, plus `X-GitHub-Event`, `X-GitHub-Delivery`, `X-Hub-Signature-256` (`sha256=<hex HMAC>`), plus Standard Webhooks `webhook-id`, `webhook-timestamp`, `webhook-signature: v1,<base64 HMAC-SHA256 over id.timestamp.body>`. | Partial |
| RA-WH-3 | Secret rotation keeps two active secrets during an overlap window; both signatures are sent. | Missing |
| RA-WH-4 | Delivery records store request and response bodies (size-capped); redelivery via `POST /repos/{owner}/{repo}/hooks/{id}/deliveries/{delivery_id}/attempts`. | Missing |
| RA-WH-5 | The `release` event is emitted on release create/publish; JSON CRUD at `/repos/{owner}/{repo}/hooks`. Payloads are built with `serde_json` structures, not string formatting. | Missing |

### 3.5 Discovery and misc (P-7, P-8)

| ID | Requirement | Status |
|---|---|---|
| RA-DSC-1 | `GET /api/v1` returns an index with links to `openapi`, health endpoints, and (`v2.0 only`) Kinetic. | Missing |
| RA-DSC-2 | `/.well-known/security.txt` (RFC 9116) is served only when the operator configures `Contact` and `Expires`; otherwise 404. Contacts are never invented. | Missing |
| RA-DSC-3 | `/.well-known/api-catalog` (RFC 9727, `application/linkset+json`) pointing at the OpenAPI document. | Missing (optional) |
| RA-IDM-1 | `Idempotency-Key` on creating POSTs (and `v2.0` Kinetic commit / push-onto): the first response is stored for 24 h and replayed; reuse with a different body → 422. | Missing |
| RA-CORS-1 | CORS is deny-by-default (no `Access-Control-Allow-Origin`). An operator allowlist `[api] cors_origins` enables exact-origin echo with `Vary: Origin`; credentials only for allowlisted origins. | Partial (implicit same-origin, undocumented) |
| RA-VER-1 | Versioning stays in the URL (`/api/v1`). `X-GitHub-Api-Version` is accepted and ignored. | Partial |
| RA-COMP-1 | JSON responses ≥ 1 KiB are gzip-compressed when `Accept-Encoding` allows (shared with [[sot:root/web-platform-baseline]] WP-CMP-1). | Missing |
| RA-STREAM-1 | Server-Sent Events primitive (chunked `text/event-stream`, `id`, `event`, `data`, `Last-Event-ID` resume) shared by Actions log streaming and `v2.0` Kinetic events. | Missing |

### 3.6 Non-goals (recorded decisions)

| Standard | Decision | Rationale |
|---|---|---|
| GraphQL API | **Not adopted** | GitHub-class REST clients are the compatibility target; a second query language doubles the authorization surface. |
| WebSocket API | **Not adopted** | SSE (RA-STREAM-1) covers server-to-client push with plain HTTP/1.1. |
| JSON:API / HAL envelopes | **Not adopted** | GitHub-class shapes are the compatibility target. |

## 4. Verification

- Unit tests: drift gate (RA-OAS-3), every-route test (RA-OAS-5), problem+json shape (RA-ERR-*),
  `Link` header construction, ETag stability, Standard Webhooks signature known-answer vector.
- Interop gate candidate recorded as **Open** in [[sot:root/interop-test-matrix]]: runtime OpenAPI
  equals the published artifact against a live clean-room `arks serve`.
