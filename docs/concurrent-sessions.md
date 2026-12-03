---
title: Concurrent sessions
description: Multi-agent revision contention — why arks exists and what is verified
nav_order: 20
interactive_widget: contention-sim
sections:
  - {name: pain, visual: contention-sim}
  - {c: timeline, name: response}
  - {c: chart, name: multi-agent, type: bar, data: multi-agent-forge}
  - {c: accordion, name: honesty}
  - {c: cta, name: next}
---

# Concurrent sessions

Why **arks** exists: many concurrent sessions hitting one Git revision system at the same time.

## What hurts

Multi-agent orchestration routinely opens **tens to hundreds of sessions** against shared repositories. Those sessions commit, merge, check out, rebase, and add or move worktrees simultaneously. Stock Git serializes heavily under that load, making revision contention the throughput bottleneck regardless of how fast the orchestrator is.

```text
Session 1 ─┐                                ┌─ Product leases & batch-apply
Session 2 ─┼─▶ Stock Git: lock contention   │
  ...      │   vs.                          ├─▶ Worktree / ref-shard mode
Session N ─┘   arks: coordinated writes ────┴─▶ Shared-index N-way support
                                                      │
                                                      ▼
                                            Standard .git on disk
```

arks is built for that revision layer. It is **not** an agent framework, scheduler, or IDE.

```bash
# Typical multi-session drop-in setup:
arks shim install
arks doctor
```

## What arks does about it

### Native Rust engine

Owns hot paths in-process so allocator and concurrency policy evolve without spawning `git` subprocesses.

### Standard `.git`

Stays interchangeable with stock Git for verified workflows, keeping the ordinary filesystem `.git` object store.

### Symmetric CLI + alias

Adopt without retraining every session on a new command name. See [Alias `git` → `arks`](../alias-git-arks/).

### Agent skill coordination

Pair the engine layer with `arks-parallel-lane` (inspect open PRs and avoid or stack around shared hot files before branching) and `arks-merge-order` (merge stacks bottom-up and restack downstream PRs with `arks rebase --onto`). See [Built-in Agent Skills](../agent-skills/#activate-in-every-session-always-on-rules) for always-on `AGENTS.md` rules.

### Product leases

Default coordination surface for multi-session and agent-oriented writers.

### High-concurrency shape

Optional selectable mode combining leases, batch-apply, and worktree/ref-sharding.

### Shared-index N-way

Separate clean-room verified bar for shared-index contention, tracked independently from the lease shape.

## Multi-agent local forge verification

*Clean-room Docker soak runs with 6 and 12 concurrent agent accounts exercising issues, PRs, reviews, conflict resolution, releases, token isolation, and all 171 forge v1 commands ([multi-agent receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261125044100-hub-local-multi-agent/receipt.json)).*

- **Concurrent storage & lease durability:** 32-thread concurrent `DurableLeaseStore::save`, 32-thread identical-OID loose-object writes, 16-thread identical-OID LFS `PUT`s, and 256-concurrent cached `ForgeStore` reads with 16 interleaved writes all pass in Docker clean-room with zero errors, zero corruption, and zero leftover `.tmp` files ([Round 1 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json) · [Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)).
- **100-agent overload contention (6/6 stress suites PASS · 0 open findings):** In a cgroup-capped Docker storm (`--cpus=1.5`, `--memory=512m`), `arks` coordinated worktrees + leases achieved **100.0%** commit success (**100/100**, `71.00 commits/s`, `0` lock errors) versus **4.0%** (`4/100`, `12.47 commits/s`, `95` lock errors) on a shared stock Git worktree, with `git fsck --full --strict` OK across all 9 waves. Full charts, 10k-monorepo, endurance soak, and chaos receipts: [Stress & resilience](../resilience/) ([final receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json)).

## Honesty (no invented Verified)

### Verified vs host-only

Verified high-concurrency, lease, and shared-index shapes cite clean-room Docker receipts in `.spec/evidence/`. Host-only runs are advisory.

### Live forge journeys

Live forge functional journeys are claimed only with receipts. Harnesses that require secrets report an honest **SKIP** when secrets are absent.

### Timing bars

All **19/19** measured clean-room journeys meet the ≤0.8× median wall-clock target, and the sole Docker hardlink run reaches **19/19** at ≤0.5×. Charts and receipts: [Performance](../performance/).

### Index sidecar

Optional index sidecars may sit **beside** `.git`; the Git object store remains standard filesystem `.git`.

### Maintainer ledgers

Detailed verification matrices and residual registers live under `.spec/` and `verify/` for maintainers. Scope exclusions: [Limits](../limits/).

## Next

[Stress & resilience](../resilience/) [Alias `git` → `arks`](../alias-git-arks/) [Built-in Agent Skills](../agent-skills/) [Completeness](../completion/) [Getting started](../getting-started/) [Performance](../performance/)
