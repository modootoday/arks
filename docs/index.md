---
layout: landing
hero_cinema: true
full_width: true
toc: false
title: arks for Git
short_title: arks
description: Agent Revision Kinetic System — Arks Core drop-in Git CLI, opt-in Arks Kinetic dual-plane stacks, Arks Hub forge client, and Arks Serve self-hosted forge.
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

**arks** — **Agent Revision Kinetic System** — is a Git-compatible revision CLI and self-hosted forge you build and run natively in one Rust binary. Start with **Arks Core** as a zero-migration drop-in (`alias git=arks`, keeping the **same `.git` on disk**), then opt into **Arks Kinetic** whenever you want stacked commits, non-blocking conflicts, full undo, 100-agent in-memory workspaces, atomic `push --onto`, and an embedded Zero-Node Graph UI.

```bash
alias git=arks
arks status
# Opt into Arks Kinetic on any Git repo:
arks kinetic enable && arks sl
```

**arks** keeps the **same `.git` on disk**, a **symmetric CLI**, and an adopt path of `alias git=arks` (optional `alias gh=arks`). Self-host with **Arks Serve** (`arks serve`), open the local graph UI via **`arks ui`**, and run **Arks Hub** forge commands flat (`arks pr`, …). It is the deterministic revision layer for multi-session and agent swarm environments — **not** an agent framework.

[Install & setup](install/) [Arks Kinetic](kinetic/) [Arks Serve](self-host/) [Arks Hub](arks-hub/) [Completeness](completion/) [Concurrent sessions](concurrent-sessions/) [Source](https://github.com/modootoday/arks)

## Why try arks

- **Arks Core — 185/185 CLI Verified & monorepo scale** — Everyday Git porcelain, Reftable v1/v2, native Git LFS, `replay`, `maintenance`, `subtree`, 1:1 stock-Git exhaustive oracle, and **22/24** 10k-monorepo & deep-history workloads at **`0.697×`** geomean vs Git 2.43.0 with zero `git`/`gh` subprocesses. `status:available`
- **Arks Kinetic — opt-in dual-plane `.git`, zero pollution** — Stable 128-bit `ChangeUid`s, non-blocking algebraic conflicts isolated under `.git/arks/kinetic/` (`git fsck --full --strict` clean across 1,000 interleaved ops), lock-free 64-process `K-Journal` undo, portable `refs/notes/arks/meta` history, Guarded Auto-Snapshot, `arks absorb`, and Revsets. `status:available`
- **Built for 100-agent concurrency & autonomous swarms** — Scoped leases, shared-index N-way, **100/100** concurrent in-memory/CoW workspaces (`arks ws`) on 50k files, **32/32** first-attempt server-side `push --onto` (`0` rejects), and **24/24** attested swarm fan-in (`arks sandbox` + Headless Cloud Commit API). `status:available`
- **Arks Serve, Arks Hub & Zero-Node `arks ui`** — Single-binary `arks serve --root` ships Smart HTTP (Keep-Alive), in-process SSH & TLS, 171/171 verified Arks Hub forge commands, embedded strict-CSP `/graph`·`/stacks`·`/agents/topology` views, RBAC/2FA/audit logs, and **`0/140`** OSV CVEs. `status:available`

## Clean-room timings (sample)

Selected medians from a Docker clean-room receipt (stock Git 2.39.5 vs release `arks`). Read them as wall-clock evidence on shared journeys — including ones that show up under parallel workflows — **not** as a “faster than Git” slogan.

*Median wall-clock ms on selected journeys (Docker clean-room measurement at tip `79fc9bf`, comparing stock Git 2.39.5 and release `arks`)*

Clean-room Docker receipts cover **19/19** journeys at or under `0.8×` wall-clock time (**19/19** at or under `0.5×` in the sole hardlink run), **22/24** `v1.3.0` scale workloads (`0.697×` geomean), and **21/21** Arks Kinetic, zero-coercion interop & engine integrity suites across **23** Kinetic verbs incl. `history` (**0** `v1.x` regressions, `0/140` OSV CVEs; `/dev/fuse` host-gated; [integrated receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) · [engine integrity receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json)). See [Performance](performance/) and [Arks Kinetic](kinetic/).

Overload saturation, 100-agent contention, 10k-file monorepos, 5-minute soaks, and chaos drills passed **6/6** suites with **0** findings ([Stress & resilience](resilience/)). For feature boundaries and install channels, see [Git vs arks](git-vs-arks/), [Completeness](completion/), and [Install & setup](install/).

## Next

[Install & setup](install/) [Explore Arks Kinetic](kinetic/) [Stress & resilience](resilience/) [See completeness](completion/)
