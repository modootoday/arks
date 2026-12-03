---
title: CLI & Checks API
description: Authenticate as a GitHub App with arks auth app, mint short-lived installation tokens, wire Git HTTPS credentials, and publish Check Runs
nav_order: 47
sections:
  - auth
  - tokens
  - credentials
  - checks
  - {c: cta, name: next}
---

# CLI & Checks API (`arks auth app`)

The single `arks` binary includes native GitHub App authentication and Checks API client support in pure Rust — with zero `gh`, `git`, or `openssl` subprocesses.

## Authenticate as a GitHub App

Use `arks auth app` interactively or in headless CI pipelines:

```bash
# Store GitHub App credentials for a target host:
arks auth app login \
  --app-id "$ARKS_APP_ID" \
  --installation-id "$ARKS_APP_INSTALLATION_ID" \
  --key-file /run/secrets/arks-app.pem

# Print an active 1-hour installation access token:
arks auth app token --installation-id "$ARKS_APP_INSTALLATION_ID"

# Inspect active GitHub App authentication status:
arks auth app status
```

| Environment Variable | Purpose |
|----------------------|---------|
| `ARKS_APP_ID` | Numeric GitHub App ID |
| `ARKS_APP_INSTALLATION_ID` | Target installation ID |
| `ARKS_APP_PRIVATE_KEY` | PEM private key injected via CI secret environment |
| `ARKS_APP_PRIVATE_KEY_FILE` | Path to a mounted PEM private key file (never commit keys to Git) |

## RS256 JWT & installation token lifecycle

- **In-process RS256 signing:** Signs GitHub App JWTs in pure Rust (`ring`) with `iat = now - 60s` (clock-skew margin), `exp = now + 540s` (`<= 10` minutes), and `iss = <app_id>`.
- **Automatic token refresh:** Exchanges the JWT at `POST /app/installations/{installation_id}/access_tokens` for a 1-hour installation token and caches it securely, refreshing automatically when remaining TTL drops below 5 minutes.

## Git HTTPS credential helper integration

When configured for GitHub App authentication, `arks credential` can emit `username=x-access-token` and `password=<installation_token>` for HTTPS Git clones, fetches, and pushes while keeping the normative boundary between forge API auth (`arks auth`) and Git remote credentials.

## Native Checks API client

`arks-hub` speaks directly to GitHub's Check Runs REST endpoints:

| Endpoint | Capabilities |
|----------|--------------|
| `POST /repos/{owner}/{repo}/check-runs` | Create Check Runs with status, conclusion, summary, and line-level annotations |
| `PATCH /repos/{owner}/{repo}/check-runs/{check_run_id}` | Update in-progress checks upon asynchronous completion |

- **Rate-limit resilience:** Honors `x-ratelimit-remaining` and `retry-after` headers with bounded backoff.
- **Verification note:** Loopback mock and unit tests cover RS256 signing, token exchange, and Checks API serialization; live GitHub.com end-to-end checks remain secrets-gated opt-in.

## Next

[Arks Build overview](../arks-build/) [Lease Guard & Policy Gate](../arks-build-policy/) [BYO Webhook Server](../arks-build-server/) [Arks Hub](../arks-hub/)
