---
layout: landing
hero_cinema: true
full_width: true
toc: false
title: arks for Git
short_title: arks
description: Agent Revision Kinetic System — Git-compatible revision CLI for multi-session contention.

sections:
  - {c: features, name: why, cols: 3}
  - {c: chart, name: timings, type: bar, data: m18-highlight-ms}
  - {c: cta, name: next, bleed: true}
---

**arks** — **Agent Revision Kinetic System** — is a Git-compatible revision CLI you build and run natively. It exists because **multi-agent and multi-session orchestration** put tens to hundreds of concurrent writers on the same repositories — and Git revision contention becomes the limiter.

```bash
alias git=arks
arks status
```

arks keeps the **same `.git` on disk**, a **symmetric CLI**, and an adopt path of `alias git=arks` (optional `alias gh=arks`). Self-host via **`arks serve`**; forge client leaves are flat (`arks pr`, …). It is the revision layer for those environments — **not** an agent framework.

[Getting started](getting-started/) [Completeness](completion/) [Self-host](self-host/) [Concurrent sessions](concurrent-sessions/) [Source](https://github.com/modootoday/arks)

## Why try arks

- **Built for contention** — Many concurrent sessions committing, checking out, merging, and moving worktrees. Product leases and claimed high-concurrency shapes target that load without abandoning Git interchange. `status:available`
- **Same repositories** — Everyday init, add, commit, branch, fetch, and push target ordinary Git object, ref, and index formats. `status:available`
- **Adopt by alias** — Familiar argv where claimed. Alias `git` / `gh` to `arks` (or use a PATH shim) while you evaluate. Native binary — Docker is for maintainer clean-room verification only. `status:partial`

## Clean-room timings (sample)

Selected medians from a Docker clean-room receipt (stock Git 2.39.5 vs release `arks`). Read them as wall-clock evidence on shared journeys — including ones that show up under parallel workflows — **not** as a “faster than Git” slogan.

*Median wall-clock ms on selected journeys (Docker clean-room measurement at tip `79fc9bf`, comparing stock Git 2.39.5 and release `arks`)*

Full table, ratio honesty (**19/19** measured journeys at or under 0.8× wall-clock time; **19/19** at or under 0.5× in the sole Docker hardlink run), and evidence links: [Performance](performance/). Supported vs. out-of-scope features: [Git vs arks](git-vs-arks/). Overall readiness and honest limits: [Completeness](completion/). Multi-registry installation: [Install & setup](install/).


## Next

[Build and try it](getting-started/) [Read the contention story](concurrent-sessions/) [See completeness](completion/) [See the limits](limits/)
