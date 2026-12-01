---
id: sot:root/github-app-integration
title: GitHub App integration (auth, Checks API, Lease Guard, and BYO webhook server)
status: active
created: 2026-12-01T14:10:00Z
updated: 2026-12-01T20:10:00Z
tags: [github-app, jwt, installation-token, checks-api, webhook, lease-guard, policy-gate, v1-backport, wasm, glob]
verify: manual
rel:
  depends_on:
    - sot:root/arks-hub-product-intent
    - sot:root/arks-self-host-server
    - sot:root/arks-agent-product-intent
    - sot:root/lease-concurrency-intent
    - sot:root/credential-helper-askpass
    - sot:root/multi-line-maintenance-and-session-topology
    - sot:root/product-verification-clean-room
    - sot:root/public-surface
    - adr:root/20261201061000
    - plan:root/20261201061100
  evidence: []
---

# GitHub App integration (auth, Checks API, Lease Guard, and BYO webhook server)

Version **0.2.0** (**Design** — not yet Claimed/Verified). Normative specification for open-source **GitHub App** capabilities inside the single `arks` binary across both **`v2.0`** and **`v1.0`** (per [[adr:root/20261201061000]]).

Primary GitHub API references:
- Authenticating as a GitHub App (RS256 JWT, max 10 min): <https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-json-web-token-jwt-for-a-github-app>
- Installation access tokens (1-hour TTL): <https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/authenticating-as-a-github-app-installation>
- REST API for Check Runs (GitHub App exclusive): <https://docs.github.com/en/rest/checks/runs>
- Webhook signature validation (`X-Hub-Signature-256`, 10-second timeout): <https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries>

## Rule

### 1. Shipping & hard constraints (normative)

1. **Single binary = `arks` only.** All GitHub App client, pure-rule, and BYO server capabilities ship inside the existing `arks` workspace crates (`arks-hub`, `arks-lease`, `arks-server`, `arks`). Never publish a separate `arks-github-app` binary.
2. **Hard non-invocation law:** MUST NEVER spawn `git`, `gh`, or `openssl` subprocesses on product paths. All RS256 JWT signing and HMAC-SHA256 webhook verification MUST run in-process in Rust (reusing workspace `ring`, `base64`, and `subtle` to keep zero new heavy crypto dependencies and OSV CVE-0).
3. **Zero Kinetic dependency:** Every crate surface defined in this SoT MUST remain independent of `v2.0` Kinetic internals so identical code cleanly targets both `v2.0` and `v1.0` (`port/v1.0`).
4. **Git alias DoD untouched:** `git`→`arks` alias parity and core Git porcelain semantics MUST NOT depend on GitHub App features.
5. **Public repository boundary:** Hosted multi-tenant SaaS deployment bindings, billing/entitlement logic, and production secrets are out of scope for this repository ([[sot:root/public-surface]], [[adr:root/20261201061000]]).

### 2. Phase 1 — GitHub App authentication & Checks API client (`arks-hub`)

6. **CLI surface (`arks auth app`):**
   ```text
   arks auth app login --app-id <ID> --installation-id <INST_ID> --key-file <PEM> [--host <HOST>]
   arks auth app token [--installation-id <INST_ID>] [--host <HOST>]
   arks auth app status [--host <HOST>]
   ```
   - Supports environment variable / stdin key injection for CI (`ARKS_APP_ID`, `ARKS_APP_INSTALLATION_ID`, `ARKS_APP_PRIVATE_KEY` / `ARKS_APP_PRIVATE_KEY_FILE`).
   - Private keys MUST NEVER be written into tracked repository files or `.spec/`.
7. **RS256 JWT & Installation Token lifecycle:**
   - Sign RS256 JWTs with `iat = now - 60s` (clock skew margin), `exp = now + 540s` (`<= 10 min`), `iss = <app_id>`.
   - Exchange JWT at `POST /app/installations/{installation_id}/access_tokens` for a 1-hour installation token.
   - Cache active installation tokens securely with automatic refresh when remaining TTL `< 5 min`.
8. **Git HTTPS credential integration:**
   - `arks credential` MAY emit `username=x-access-token` and `password=<installation_token>` when configured for GitHub App auth, keeping the normative split between `arks auth` (forge API) and Git remote credentials ([[sot:root/credential-helper-askpass]]).
9. **Checks API client:**
   - Provide native in-process HTTP methods in `arks-hub` for `POST /repos/{owner}/{repo}/check-runs` and `PATCH /repos/{owner}/{repo}/check-runs/{check_run_id}` (supporting conclusion, summary, and line-level annotations) plus `x-ratelimit-remaining` / `retry-after` backoff.

### 3. Phase 2 — Deterministic pure-rule engines (`arks-lease` & policy)

10. **WASM-compatible pure core:** Keep the core PR contention evaluator (**Lease Guard**) and repository policy evaluator (**Policy & Evidence Gate**, `.arks-app.toml`) as pure, filesystem-free, blocking-I/O-free Rust functions (`wasm32-unknown-unknown`-compatible; zero `std::fs`, `std::process`, `tokio`, or network I/O) so they are reusable across both native `arks` binaries and external WASM runtimes.
11. **Lease Guard rules (zero LLM cost):** Given a set of open PRs and their modified file lists plus configured hot-file patterns, deterministically detect overlapping files, hot-file lock collisions, and optional concurrent PR limits (`max_concurrent_prs`), producing a recommended merge order and Check Run report.
12. **Policy & Evidence Gate rules (zero LLM cost):** Deterministically validate `.arks-app.toml` rules including multi-line `port/*` label presence, `Port-Waiver:` enforcement, Specfold evidence/honesty checks, forbidden path patterns (`forbid_paths`), changed-file count ceilings (`max_changed_files`), and optional Conventional Commits PR title checks (`require_conventional_title`).
12a. **Additive `.arks-app.toml` schema & forward compatibility:** The parser MUST support single-line and multi-line string arrays, vendor-neutral default hot files, `*` / `**` / `?` glob matching (plus trailing `/` directory prefixes) in polynomial time, and MUST safely ignore unrecognized keys and sections (never fail-closed on forward-compatible schema additions). Canonical optional sections and fields:
    - `[lease_guard]`: `enabled` (`true`), `hot_files` (glob array), `fail_on_hot_file_collision` (`true`), `max_concurrent_prs` (`0` = unlimited).
    - `[policy_gate]`: `enabled` (`true`), `require_port_label` (`false`), `port_label_prefix` (`"port/"`), `require_port_waiver_for_none` (`true`), `require_evidence_for_claimed` (`true`), `min_body_length` (`20`), `forbid_paths` (glob array, default empty), `max_changed_files` (`0` = unlimited), `require_conventional_title` (`false`).
    - `[ux]`: `sticky_comment` (`true`), `auto_labels` (`false`), `slash_commands` (`false`).

### 4. Phase 3 — BYO self-hosted webhook server (`arks serve --github-app`)

13. **Opt-in module under `arks serve`:** Disabled by default (`arks serve --github-app-config <path>`). Fail-closed if enabled with missing webhook secret or private key.
14. **Webhook security & 10-second budget:**
    - Verify `X-Hub-Signature-256` with constant-time HMAC-SHA256 (`ring` + `subtle`); reject missing/invalid signatures with `401`/`403` before parsing payload JSON.
    - Deduplicate `X-GitHub-Delivery` IDs to guard against redeliveries.
    - Acknowledge valid webhooks with `202 Accepted` immediately and execute Check Run evaluation asynchronously so GitHub's 10-second webhook timeout is never tripped.

## Verification

1. **Spec check:** `spec check` and `agy-governance-check.py gate` clean with zero errors and zero Hangul.
2. **Authoritative clean-room verification ([[sot:root/product-verification-clean-room]]):**
   - Unit + loopback mock tests inside Docker clean-room verifying RS256 JWT generation, installation token exchange & refresh, `x-access-token` credential helper, Checks API create/update, Lease Guard overlap detection, and HMAC-SHA256 webhook signature pass/fail-closed.
3. **Live GitHub.com verification:** Secrets-gated opt-in only (same honesty model as `G28`); never invent live PASS from loopback mocks alone.
