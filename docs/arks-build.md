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

[Install Arks Build on GitHub](https://github.com/apps/arks-build) [Arks Hub](../arks-hub/) [Concurrent sessions](../concurrent-sessions/)

## What Arks Build does

| Capability | Role |
|------------|------|
| **PR Lease Guard** | Scans open pull requests and modified paths to detect overlapping files, hot-file lock collisions, and concurrent PR ceilings before merge conflicts pile up |
| **Policy & Evidence Gate** | Deterministically validates `.arks-app.toml` rules (`forbid_paths`, `max_changed_files`, Conventional Commit titles, multi-line `port/*` labels, `Port-Waiver:`, and evidence honesty) with zero LLM cost |
| **GitHub Checks API** | Publishes structured Check Runs with line-level annotations and recommended merge ordering directly on pull requests |
| **Pure WASM-ready core** | Runs the same filesystem-free, zero-I/O rule engine inside both native `arks` binaries and external WASM runtimes |

## Repository configuration (`.arks-app.toml`)

Add an optional `.arks-app.toml` file to your repository root to customize hot-file locks, path guardrails, and PR UX. Unrecognized keys and sections are safely ignored for forward compatibility:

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
require_port_label = false
port_label_prefix = "port/"
require_port_waiver_for_none = true
require_evidence_for_claimed = true
min_body_length = 20

[ux]
sticky_comment = true
auto_labels = false
slash_commands = false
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

- **In-process cryptography:** RS256 JWT signing (`iat`/`exp` <= 10 min) and constant-time `X-Hub-Signature-256` HMAC-SHA256 webhook verification run in pure Rust (`ring` + `subtle`).
- **10-second webhook budget:** Valid deliveries are deduplicated by `X-GitHub-Delivery`, acknowledged immediately with `202 Accepted`, and evaluated asynchronously.

## Honesty & boundaries

- **Deterministic rules only:** Lease Guard and Policy Gate run with zero LLM calls and never modify your repository tree.
- **Public repo boundary:** Hosted multi-tenant service operations, billing, and production secrets are out of scope for this open-source repository.
- **Verification status:** Pure-Rust `.arks-app.toml` glob/policy evaluation ships across `v1.0` and `v2.0` (cross-OS CI green); live GitHub.com end-to-end checks remain secrets-gated opt-in.

## Next

[Arks Hub](../arks-hub/) [Arks Serve](../self-host/) [Concurrent sessions](../concurrent-sessions/) [Forge security & auth](../forge-security/)
