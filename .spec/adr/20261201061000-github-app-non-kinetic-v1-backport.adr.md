---
id: adr:root/20261201061000
title: Allow non-Kinetic GitHub App integration backports to v1.0
status: active
created: 2026-12-01T14:10:00Z
updated: 2026-12-01T14:10:00Z
tags: [adr, github-app, v1-backport, multi-line, feature-freeze-exception]
rel:
  depends_on:
    - sot:root/multi-line-maintenance-and-session-topology
    - sot:root/arks-hub-product-intent
    - sot:root/public-surface
  evidence: []
---

# ADR: Allow non-Kinetic GitHub App integration backports to `v1.0`

## Context

Under [[sot:root/multi-line-maintenance-and-session-topology]], `v1.0` (`1.x` GA-LTS) is marked `feature_freeze: true` (pure `1.x`, zero Kinetic), while `v2.0` is an active pre-GA line introducing the Kinetic engine and `.git/arks/` layout.

The `arks` project is adding native **GitHub App integration** (`arks auth app`, Checks API client, pure Lease Guard / Policy rules, and BYO `arks serve --github-app`). None of these protocol or client surfaces depend on the `v2.0` Kinetic engine, yet `v1.x` is currently the sole live GA release line used by operators and CI pipelines (including `arks` own multi-line `auto-port` automation).

## Decision

1. **Scoped `v1.0` backport exception (non-Kinetic only):**
   - `v1.0` remains `feature_freeze: true` for all Kinetic engine work and general feature expansion.
   - **Non-Kinetic GitHub App integration slices** specified in [[sot:root/github-app-integration]] (`arks auth app` RS256 JWT + Installation Access Token + `arks credential` integration, Checks API client, pure Lease Guard / Policy rules, and BYO `arks serve --github-app`) are explicitly approved for delivery onto **both `v2.0` and `v1.0`** via explicit `port/v1.0` PR labels (as a minor `1.x` release).
   - Every backported slice MUST remain zero-Kinetic, zero-`git`/`gh`-spawn, zero-`gix`/`celir`, and verified under [[sot:root/product-verification-clean-room]].
2. **Public repository scope boundary:**
   - This repository owns only the open-source single-binary CLI, library crates, and self-hosted BYO server modules. Hosted multi-tenant SaaS infrastructure, cloud deployment bindings, billing logic, and production secrets are strictly out of scope for this repository ([[sot:root/public-surface]]).

## Consequences

- **Positive:** Live `v1.x` GA users and CI pipelines gain PAT-free short-lived GitHub App authentication immediately without waiting for `v2.0` GA, while this public repository stays cleanly focused on the open-source engine and CLI.
- **Trade-offs:** GitHub App PRs targeting `v2.0` must keep commits isolated from Kinetic-only files so `port/v1.0` cherry-picks apply cleanly.
