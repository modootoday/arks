---
layout: landing
hero_cinema: true
full_width: true
toc: false
title: arks for Git
short_title: arks
description: Agent Revision Kinetic System — Drop-in Git CLI, opt-in Kinetic Mode (v2.0), and single-binary self-hosted forge.
schema:
  type: SoftwareApplication
  applicationCategory: DeveloperApplication
  operatingSystem: Linux, macOS, Windows
  softwareVersion: "2.0.0-dev"
  license: https://github.com/modootoday/arks/blob/main/LICENSE
  downloadUrl: https://github.com/modootoday/arks/releases
  offers:
    type: Offer
    price: 0
    priceCurrency: USD

sections:
  - {c: features, name: why, cols: 2}
  - {c: chart, name: timings, type: bar, data: m18-highlight-ms}
  - {c: cta, name: next, bleed: true}
---

**arks** — **Agent Revision Kinetic System** — is a Git-compatible revision CLI and self-hosted forge you build and run natively. Start as a zero-migration drop-in (`alias git=arks`, keeping the **same `.git` on disk**), then opt into **Kinetic Mode (`v2.0`)** whenever you want stacked commits, non-blocking conflicts, full undo, 100-agent in-memory workspaces, atomic `push --onto`, and an embedded Zero-Node Graph UI.

```bash
alias git=arks
arks status
# Opt into Kinetic Mode on any Git repo:
arks kinetic enable && arks sl
```

arks keeps the **same `.git` on disk**, a **symmetric CLI**, and an adopt path of `alias git=arks` (optional `alias gh=arks`). Self-host via **`arks serve`**; local graph UI via **`arks ui`**; forge client leaves are flat (`arks pr`, …). It is the deterministic revision layer for multi-session and agent swarm environments — **not** an agent framework.

[Install & setup](install/) [Kinetic Mode](kinetic/) [Forge Web UI](forge-web-ui/) [Completeness](completion/) [Self-host](self-host/) [Concurrent sessions](concurrent-sessions/) [Source](https://github.com/modootoday/arks)

## Why try arks

- **185/185 CLI Verified (0 Partial) & `v1.3` scale engine** — Everyday Git porcelain, Reftable v1/v2, native Git LFS, `replay`, `maintenance`, `subtree`, 1:1 stock-Git exhaustive oracle, and **22/24** 10k-monorepo & deep-history workloads at **`0.697×`** geomean vs Git 2.43.0 with zero `git`/`gh` subprocesses. `status:available`
- **Opt-in Kinetic Mode (`v2.0`) — pure `.git`, zero pollution** — Stable 128-bit `ChangeUid`s, non-blocking algebraic conflicts isolated under `.git/arks/v2/` (`git fsck --full --strict` clean across 1,000 interleaved ops), lock-free 64-process `K-Journal` undo, Guarded Auto-Snapshot, `arks absorb`, and Revsets. `status:available`
- **Built for 100-agent concurrency & autonomous swarms** — Product leases, shared-index N-way, **100/100** concurrent in-memory/CoW workspaces (`arks ws`) on 50k files, **32/32** first-attempt server-side `push --onto` (`0` rejects), and **24/24** attested swarm fan-in (`arks sandbox` + Headless Cloud Commit API). `status:available`
- **Single-binary self-hosted forge & Zero-Node `arks ui`** — `arks serve --root` ships Smart HTTP (Keep-Alive), in-process SSH & TLS, 171/171 verified forge client commands, embedded strict-CSP `/graph`·`/stacks`·`/agents/topology` views, RBAC/2FA/audit logs, and **`0/140`** OSV CVEs. `status:available`

## Clean-room timings (sample)

Selected medians from a Docker clean-room receipt (stock Git 2.39.5 vs release `arks`). Read them as wall-clock evidence on shared journeys — including ones that show up under parallel workflows — **not** as a “faster than Git” slogan.

*Median wall-clock ms on selected journeys (Docker clean-room measurement at tip `79fc9bf`, comparing stock Git 2.39.5 and release `arks`)*

Full table, ratio honesty (**19/19** measured journeys at or under 0.8× wall-clock time; **19/19** at or under 0.5× in the sole Docker hardlink run; **22/24** `v1.3.0` 10k-monorepo & deep-history scale workloads at `0.697×` geometric mean and `0.98×` pack size; **10/10** `v2.0` Kinetic scale & swarm suites PASS with `0/140` OSV CVEs), and evidence links: [Performance](performance/) and [Kinetic Mode](kinetic/). Overload saturation, 100-agent contention, 10k-file monorepo, 5-minute soak, and chaos injection receipts (**6/6 suites PASS · 0 open findings**): [Stress & resilience](resilience/). Supported vs. out-of-scope features: [Git vs arks](git-vs-arks/). Overall readiness and honest limits: [Completeness](completion/). Multi-registry installation: [Install & setup](install/).


## Next

[Install & setup](install/) [Explore Kinetic Mode](kinetic/) [Read the contention story](concurrent-sessions/) [Stress & resilience](resilience/) [See completeness](completion/) [See the limits](limits/)
