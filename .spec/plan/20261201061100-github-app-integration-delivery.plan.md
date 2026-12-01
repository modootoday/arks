---
id: plan:root/20261201061100
title: GitHub App integration bottom-up delivery plan (v2.0 + v1.0 backport)
status: active
created: 2026-12-01T14:11:00Z
updated: 2026-12-01T14:11:00Z
tags: [plan, github-app, bottom-up, v2, v1-backport]
rel:
  depends_on:
    - sot:root/github-app-integration
    - adr:root/20261201061000
  evidence: []
---

# GitHub App integration bottom-up delivery plan

Executable bottom-up delivery waves for [[sot:root/github-app-integration]] across `v2.0` and `v1.0` (via `port/v1.0`, zero Kinetic dependency).

## Wave 1 — In-process RS256 JWT, Installation Token & Checks API (`arks-hub`)
- Implement RS256 JWT signer using existing workspace `ring` 0.17 + `base64` (PKCS#8 and PKCS#1 RSA PEM parsing without spawning `openssl`).
- Implement installation access token exchange (`POST /app/installations/{id}/access_tokens`) with TTL caching and `< 5 min` refresh.
- Implement GitHub Check Runs REST client (`POST`/`PATCH` `/repos/{o}/{r}/check-runs`) with rate-limit backoff.
- Wire `arks auth app login|token|status` and `arks credential` `x-access-token` support.
- Verify in Docker clean-room against loopback mock HTTP server; port to `v1.0` via `port/v1.0`.
- Dogfood in `modootoday/arks` CI (`auto-port.yml`) to replace static PATs with short-lived GitHub App tokens.

## Wave 2 — Pure Lease Guard & Policy/Evidence Rule Engine (`arks-lease`)
- Implement pure, WASM-compatible PR contention evaluator (file overlap + hot-file lock collisions + merge-order recommendation).
- Implement pure `.arks-app.toml` Policy & Evidence Gate evaluator (multi-line `port/*` check, `Port-Waiver:`, evidence honesty).
- Add unit tests + Docker clean-room verification; port to `v1.0` via `port/v1.0`.

## Wave 3 — BYO Self-Host Webhook Module (`arks serve --github-app`)
- Add opt-in `--github-app-config` listener route to `arks-server` with constant-time `X-Hub-Signature-256` verification (`ring` + `subtle`), `X-GitHub-Delivery` deduplication, and fail-fast `202 Accepted` async dispatch.
- Verify in Docker clean-room (valid signature, tampered signature `401/403`, duplicate delivery idempotency, loopback Check Run emission); port to `v1.0` via `port/v1.0`.
