---
title: BYO Webhook Server
description: Self-host your own GitHub App webhook listener with arks serve --github-app-config, HMAC-SHA256 verification, and 10-second async delivery
nav_order: 48
sections:
  - launch
  - security
  - runtime
  - boundaries
  - {c: cta, name: next}
---

# BYO Webhook Server (`arks serve --github-app`)

If your organization prefers running a private, self-hosted GitHub App instead of the hosted **Arks Build** service, `arks serve` includes an opt-in BYO webhook listener inside the same single binary.

## Launch in BYO mode

The GitHub App webhook module is **disabled by default** and fails closed if enabled without a valid webhook secret and private key:

```bash
# Start arks serve with an explicit GitHub App configuration file:
arks serve --github-app-config /etc/arks/github-app.toml /srv/arks/repos
```

Place a TLS-terminating reverse proxy (Caddy or nginx — see [Operations & deploy](../operations/)) in front of Internet-facing webhook endpoints.

## Webhook security & 10-second budget

| Guardrail | Behavior |
|-----------|----------|
| **Constant-time HMAC-SHA256** | Verifies `X-Hub-Signature-256` using in-process `ring` + `subtle` before parsing payload JSON; rejects missing or invalid signatures with `401` / `403` |
| **Delivery deduplication** | Tracks `X-GitHub-Delivery` IDs to ignore duplicate redeliveries safely |
| **Immediate `202 Accepted`** | Acknowledges verified deliveries immediately and evaluates Lease Guard + Policy Gate Check Runs asynchronously so GitHub's 10-second webhook timeout is never tripped |

## Shared pure-Rust & WASM core

The BYO server invokes the exact same pure-Rust `arks-lease` rule evaluator used by the CLI and external WASM runtimes — zero `std::fs`, `std::process`, or LLM calls during rule evaluation, and zero dependency on `v2.0` Kinetic internals.

## Operational boundaries

- **Single binary:** Ships inside `arks` (`arks-server` + `arks-lease` + `arks-hub`); there is no separate `arks-github-app` release binary.
- **Public repository scope:** Multi-tenant SaaS hosting bindings, billing, and production secrets remain outside this open-source repository.
- **Git alias parity untouched:** Enabling or disabling the GitHub App module has zero impact on `alias git=arks` or `.git` object store compatibility.

## Next

[Arks Build overview](../arks-build/) [Lease Guard & Policy Gate](../arks-build-policy/) [CLI & Checks API](../arks-build-cli/) [Operations & deploy](../operations/)
