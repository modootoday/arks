---
layout: landing
hero_cinema: true
full_width: true
toc: false
title: arks for Git
short_title: arks
description: Agent Revision Kinetic System — Arks Core drop-in Git CLI, Arks Hub forge client, and Arks Serve single-binary forge for multi-session contention.
schema:
  type: SoftwareApplication
  applicationCategory: DeveloperApplication
  operatingSystem: Linux, macOS, Windows
  softwareVersion: "1.3.1"
  license: https://github.com/modootoday/arks/blob/main/LICENSE
  downloadUrl: https://github.com/modootoday/arks/releases
  offers:
    type: Offer
    price: 0
    priceCurrency: USD

sections:
  - {c: features, name: why, cols: 3}
  - {c: chart, name: timings, type: bar, data: m18-highlight-ms}
  - {c: cta, name: next, bleed: true}
---

**arks** — **Agent Revision Kinetic System** — is a Git-compatible revision CLI and self-hosted forge you build and run natively in one Rust binary. It exists because **multi-agent and multi-session orchestration** put tens to hundreds of concurrent writers on the same repositories — and Git revision contention becomes the limiter.

```bash
alias git=arks
arks status
```

**Arks Core** keeps the **same `.git` on disk**, a **symmetric CLI**, and an adopt path of `alias git=arks` (optional `alias gh=arks`). Self-host with **Arks Serve** (`arks serve`) and run **Arks Hub** forge commands flat (`arks pr`, …). It is the revision layer for concurrent sessions — **not** an agent framework.

[Install & setup](install/) [Arks Serve](self-host/) [Arks Hub](arks-hub/) [Forge Web UI](forge-web-ui/) [Completeness](completion/) [Concurrent sessions](concurrent-sessions/) [Source](https://github.com/modootoday/arks)

## Why try arks

- **Arks Core — 185/185 CLI Verified (0 Partial)** — Everyday Git porcelain, Reftable v1/v2, native Git LFS, `replay`, `maintenance`, `subtree`, and a 1:1 stock-Git exhaustive oracle verified in Docker against Git 2.39.5 with zero `git`/`gh` subprocesses. `status:available`
- **Built for multi-session contention** — Scoped leases, batch-apply, worktree/ref-shard, shared-index N-way coordination, and 32-thread atomic `.tmp` durability on the same filesystem `.git` directory. `status:available`
- **Arks Serve & Arks Hub in one binary** — `arks serve --root` ships Smart HTTP (HTTP/1.1 Keep-Alive), in-process SSH & TLS, 171/171 verified Arks Hub forge client commands, and a `0/135` CVE-zero embedded SSR Web UI with RBAC, 2FA, and audit logs. `status:available`

## Clean-room timings (sample)

Selected medians from a Docker clean-room receipt (stock Git 2.39.5 vs release `arks`). Read them as wall-clock evidence on shared journeys — including ones that show up under parallel workflows — **not** as a “faster than Git” slogan.

*Median wall-clock ms on selected journeys (Docker clean-room measurement at tip `79fc9bf`, comparing stock Git 2.39.5 and release `arks`)*

Full table, ratio honesty (**19/19** measured journeys at or under 0.8× wall-clock time; **19/19** at or under 0.5× in the sole Docker hardlink run; **22/24** `v1.3.0` 10k-monorepo & deep-history scale workloads at `0.697×` geometric mean and `0.98×` pack size), and evidence links: [Performance](performance/). Overload saturation, 100-agent contention, 10k-file monorepo, 5-minute soak, and chaos injection receipts (**6/6 suites PASS · 0 open findings**): [Stress & resilience](resilience/). Supported vs. out-of-scope features: [Git vs arks](git-vs-arks/). Overall readiness and honest limits: [Completeness](completion/). Multi-registry installation: [Install & setup](install/).


## Next

[Install & setup](install/) [Read the contention story](concurrent-sessions/) [Stress & resilience](resilience/) [See completeness](completion/) [See the limits](limits/)
