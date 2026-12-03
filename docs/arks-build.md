---
title: Arks Build (GitHub App)
description: GitHub App for multi-agent PR Lease Guard, deterministic .arks-app.toml Policy & Evidence Gate, Checks API reporting, and BYO webhook serving
nav_order: 45
sections:
  - what
  - config
  - byo
  - honesty
  - {c: cta, name: next}
---

# Arks Build (GitHub App)

**Arks Build** brings multi-session revision contention protection directly to GitHub pull requests. It evaluates open PRs with deterministic, zero-LLM Rust rules — **PR Lease Guard** and the **`.arks-app.toml` Policy & Evidence Gate** — and reports merge order and policy checks through the GitHub Checks API.

[Install Arks Build on GitHub](https://github.com/apps/arks-build) [Lease Guard & Policy Gate](../arks-build-policy/) [CLI & Checks API](../arks-build-cli/) [BYO Webhook Server](../arks-build-server/)

## What Arks Build does

| Capability | Role | Deep Dive |
|------------|------|-----------|
| **PR Lease Guard** | Detects overlapping files, hot-file lock collisions, and concurrent PR ceilings across open pull requests | [Lease Guard & Policy Gate](../arks-build-policy/) |
| **Policy & Evidence Gate** | Validates `.arks-app.toml` rules (`forbid_paths`, `max_changed_files`, Conventional Titles, `port/*`, evidence honesty) with zero LLM cost | [Lease Guard & Policy Gate](../arks-build-policy/) |
| **CLI & Checks API** | In-process RS256 JWTs, 1-hour installation tokens, `x-access-token` HTTPS credentials, and Check Run reporting (`arks auth app`) | [CLI & Checks API](../arks-build-cli/) |
| **BYO Webhook Server** | Opt-in self-hosted GitHub App webhook listener (`arks serve --github-app-config`) with constant-time HMAC-SHA256 and `202 Accepted` async execution | [BYO Webhook Server](../arks-build-server/) |

## Repository configuration (`.arks-app.toml`)

Add an optional `.arks-app.toml` file to your repository root to customize hot-file locks, path guardrails, and PR UX. Unrecognized keys and sections are safely ignored for forward compatibility (full field reference: [Lease Guard & Policy Gate](../arks-build-policy/)):

```toml
[lease_guard]
enabled = true
hot_files = [
  "Cargo.toml",
  "Cargo.lock",
  "crates/arks/src/cmd/mod.rs",
]
fail_on_hot_file_collision = true
max_concurrent_prs = 3

[policy_gate]
enabled = true
forbid_paths = [".env*", ".spec.local/**"]
max_changed_files = 50
require_conventional_title = true

[ux]
sticky_comment = true
```

## Self-hosted / BYO mode & CLI (`arks auth app`)

Teams that prefer running their own private GitHub App installation can authenticate and serve webhooks from the same single `arks` binary with zero `gh` or `openssl` subprocesses:

```bash
# Authenticate as a GitHub App (in-process RS256 JWT + 1-hour installation tokens):
arks auth app login --app-id "$ARKS_APP_ID" --installation-id "$ARKS_APP_INSTALLATION_ID" --key-file app.pem
arks auth app status

# Optional opt-in BYO webhook listener under arks serve:
arks serve --github-app-config /etc/arks/github-app.toml /srv/arks/repos
```

See [CLI & Checks API](../arks-build-cli/) and [BYO Webhook Server](../arks-build-server/) for complete setup details.

## Honesty & boundaries

- **Deterministic rules only:** Lease Guard and Policy Gate run with zero LLM calls and never modify your repository tree.
- **Public repo boundary:** Hosted multi-tenant service operations, billing, and production secrets are out of scope for this open-source repository.
- **Verification status:** Pure-Rust `.arks-app.toml` glob/policy evaluation ships across `v1.0` and `v2.0` (cross-OS CI green); live GitHub.com end-to-end checks remain secrets-gated opt-in.

## Next

[Lease Guard & Policy Gate](../arks-build-policy/) [CLI & Checks API](../arks-build-cli/) [BYO Webhook Server](../arks-build-server/) [Arks Hub](../arks-hub/)
