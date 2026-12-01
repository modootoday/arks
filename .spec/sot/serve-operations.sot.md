---
id: sot:root/serve-operations
title: arks serve operations baseline (shutdown, probes, backup, proxies, jobs, config)
status: active
created: 2026-12-01T05:50:00Z
updated: 2026-12-01T05:50:00Z
tags: [ops, shutdown, probes, metrics, backup, migrations, proxy, logging, jobs, config, serve, dual-line]
verify: manual
rel:
  depends_on:
    - sot:root/arks-self-host-server
    - sot:root/arks-server
    - sot:root/rest-api-standards
    - sot:root/identity-and-access
    - sot:root/product-verification-clean-room
  governs:
    - crates/arks-server/src/serve.rs
    - crates/arks/src/cmd/server.rs
    - deploy
---

# arks serve operations baseline

Version **0.1.0**. Normative operational contract for `arks serve` on both `v1.0` and `v2.0`.
Lockstep unless a row says `v2.0 only`. Statuses are honest; documentation must not claim a row
before it is Implemented, and nothing is Verified without a clean-room receipt per
[[sot:root/product-verification-clean-room]]. No product path spawns stock `git` or `gh`.

## 1. Primary sources

- POSIX signals (`SIGTERM`, `SIGINT`, `SIGHUP`) — https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/signal.h.html
- Kubernetes liveness/readiness probe semantics — https://kubernetes.io/docs/concepts/configuration/liveness-readiness-startup-probes/
- Prometheus text exposition format — https://prometheus.io/docs/instrumenting/exposition_formats/
- RFC 7239 Forwarded HTTP extension — https://www.rfc-editor.org/rfc/rfc7239 (§4, §5.2 `for`, §5.4 `proto`)
- W3C Trace Context — https://www.w3.org/TR/trace-context/ (§3.2 `traceparent`)
- RFC 5424 syslog protocol — https://www.rfc-editor.org/rfc/rfc5424
- RFC 5321 SMTP — https://www.rfc-editor.org/rfc/rfc5321 ; RFC 3207 STARTTLS — https://www.rfc-editor.org/rfc/rfc3207
- Git repository layout (`refs`, `objects/pack`) — https://git-scm.com/docs/gitrepository-layout
- Dockerfile `HEALTHCHECK` — https://docs.docker.com/reference/dockerfile/#healthcheck
- Sigstore cosign — https://docs.sigstore.dev/cosign/signing/signing_with_containers/
- Helm chart format — https://helm.sh/docs/topics/charts/

## 2. Requirements

### 2.1 Lifecycle and health (O-1, O-2)

| ID | Requirement | Status |
|---|---|---|
| SO-SHUT-1 | On `SIGTERM` or `SIGINT`: stop accepting, flip `/readyz` to 503, drain in-flight requests, pushes, and queued jobs for up to `ARKS_SHUTDOWN_GRACE_SECS` (default 30), then exit. Signal capture reuses the existing `SIGHUP` mechanism in the `arks` binary; `arks-server` stays `forbid(unsafe_code)`. | Missing (exits without drain) |
| SO-SHUT-2 | Operator docs describe drain only after SO-SHUT-1 is Implemented with a receipt. | Implemented (docs state no drain) |
| SO-PROBE-1 | `/livez` = process alive (200). `/readyz` = store writable, disk headroom above threshold, not shutting down, job workers alive; 503 with a JSON reason otherwise. `/healthz` stays an alias of `/readyz`. | Partial (`/healthz` only; `/readyz` always ok) |
| SO-MET-1 | `/metrics` is served only to loopback peers or with `Authorization: Bearer <metrics_token>`; otherwise 404. | Missing (unauthenticated) |
| SO-MET-2 | Series: `http_requests_total{route,method,code}`, `http_request_duration_seconds` histogram, `git_upload_pack_total`, `git_receive_pack_total`, `lfs_bytes_total`, `webhook_deliveries_total{result}`, `job_queue_depth`, `sessions_active`, `build_info`. | Partial (3 series) |

### 2.2 Data safety (O-3, O-4)

| ID | Requirement | Status |
|---|---|---|
| SO-BAK-1 | `arks serve backup --out <dir>`: take the store write lock, copy store JSON atomically, then per repository copy a ref snapshot followed by objects (packs before loose objects) so every snapshotted ref is reachable; write a SHA-256 manifest. Online and crash-consistent. | Missing (offline tar script) |
| SO-BAK-2 | `arks serve restore --verify <dir>` checks the manifest and runs a native connectivity check. | Missing |
| SO-MIG-1 | Store files carry `"schema_version": N`. Startup runs an ordered migration chain after an automatic backup; a version newer than the binary supports fails closed with a clear error. | Missing |

### 2.3 Network edge (O-5, O-10)

| ID | Requirement | Status |
|---|---|---|
| SO-PRX-1 | `[server] trusted_proxies` (CIDR list). Only when the TCP peer is trusted are `Forwarded` (RFC 7239, preferred) and `X-Forwarded-For` / `-Proto` / `-Host` honored; otherwise they are ignored. Cookie `Secure`, rate-limit keys, and audit IPs all use the resolved client address. | Missing (`X-Forwarded-Proto` trusted unconditionally) |
| SO-LIM-1 | Global per-client limiter shared with [[sot:root/rest-api-standards]] RA-RL-*. | Missing (login only) |
| SO-LIM-2 | Repository size and LFS storage quotas; exceeding pushes are rejected (413 for the request, 507 for storage). | Missing |
| SO-LIM-3 | Bounded concurrency (`ARKS_HTTP_MAX_CONCURRENCY`, default 128) with 503 + `Retry-After`. | Implemented |

### 2.4 Observability and jobs (O-6, O-7)

| ID | Requirement | Status |
|---|---|---|
| SO-LOG-1 | Optional JSON access log lines `{ts, request_id, method, route, status, dur_ms, bytes, actor, ip}`. | Missing |
| SO-LOG-2 | `X-Request-Id` accepted (validated) or generated, echoed on the response, and logged; W3C `traceparent` parsed and logged. OTLP export is a non-goal for this version. | Missing |
| SO-JOB-1 | Persistent job queue under the server data directory (JSONL plus atomic rename), N workers. Job kinds: webhook delivery, mail, session and device-code expiry, native `gc`/`repack` maintenance, audit retention, and `v2.0 only` fabric ref GC. | Missing |

### 2.5 Configuration (O-9)

| ID | Requirement | Status |
|---|---|---|
| SO-CFG-1 | `arks serve --config arks.toml` with environment overrides; `arks serve config check` and `arks serve config print --redacted`. | Missing (scattered env vars) |
| SO-CFG-2 | Every secret setting has a `*_FILE` variant read at startup. | Missing |

### 2.6 Integrations and packaging (O-11, O-12, O-13)

| ID | Requirement | Status |
|---|---|---|
| SO-SMTP-1 | The CLI SMTP client moves to a shared lower crate and `arks serve` uses it for notifications, password reset, and 2FA alerts (no subprocess). | Missing |
| SO-ACT-1 | Actions execution is **disabled by default**. An external container-runner mode is available only behind explicit configuration. No in-tree namespace or `unsafe` sandbox code. | Partial (host `/bin/sh`) |
| SO-MIR-1 | Pull and push mirrors run as native fetch/push jobs on the job runner. | Missing |
| SO-AUD-1 | Audit retention policy and optional RFC 5424 syslog forwarding. | Partial (`ARKS_AUDIT_MAX_ENTRIES` only) |
| SO-PKG-1 | Container image `HEALTHCHECK` targets `/livez`; release images are signed with cosign keyless signing in the release workflow. | Missing |
| SO-PKG-2 | Helm chart under `deploy/helm/arks`. | Missing |
| SO-PKG-3 | systemd unit, Caddy and nginx reverse-proxy templates, CycloneDX SBOM. | Implemented |

### 2.7 Non-goals (recorded decisions)

| Item | Decision | Rationale |
|---|---|---|
| Multi-node clustering / shared store | **Not planned** | Single-process design; fencing in `v2.0` is single-node only. |
| OTLP trace export | **Deferred-with-owner** | Logs carry `traceparent`; exporter needs a protocol client. |
| In-tree Actions sandbox (namespaces, seccomp) | **Not adopted** | Requires `unsafe`; external runner mode instead. |

## 3. Verification

- Unit tests per row; integration tests drive `arks serve` over loopback (signal drain observed,
  probes, metrics gating, proxy resolution, backup/restore round trip, migration fail-closed).
- Interop gate candidates recorded as **Open** in [[sot:root/interop-test-matrix]] until a
  clean-room receipt exists.
