---
title: Overview
description: What arks is — Agent Revision Kinetic System for Git-compatible multi-session work
nav_order: 10
sections:
  - architecture
  - motive
  - what
  - priorities
  - naming
  - {c: cta, name: next}
---

# Overview

**arks** (**arks for Git**) is a **native Rust**, Git-compatible revision CLI and self-hosted forge built for agent and multi-session environments that contend heavily on Git's revision layer.

You install and run the single native `arks` binary on your machine. Docker is used by maintainers for clean-room verification, not as the end-user runtime.

## Architecture at a glance

![arks Single-Binary Layered Workspace Architecture](../assets/diagrams/crate-rings.svg)

```text
Developer / Agent Sessions
          │
          ▼
  ┌────────────────────────────────────┐
  │         Single binary: arks        │
  ├────────────────────────────────────┤
  │ Arks Core   (git drop-in + leases) │───┐
  │ Arks Hub    (gh-parity client)     │   ├──▶ Standard .git on disk
  │ Arks Serve  (HTTP/SSH/TLS/Web UI)  │   │    (+ leases, ref-shard, shared-index)
  │ Arks Daemon (git:// daemon parity) │───┘            ▲
  └────────────────────────────────────┘                │ 100% interoperable
                                                        ▼
                                                   Stock Git
```

```bash
# Inspect your environment and start using Arks Core on any Git repo:
arks doctor
arks status
```

## Motive

In multi-agent orchestration, **tens to hundreds of concurrent sessions** share repositories. Commit, worktree, merge, checkout, and ref updates contend on locks and cap parallel throughput.

**arks** addresses that revision layer with a native Rust engine inside a standards-first envelope: **Arks Core** (drop-in Git CLI, scoped leases, ref-sharding, shared-index), **Arks Hub** (flat `gh`-parity forge client), **Arks Serve** (single-binary self-hosted forge), and **Arks Daemon** (`git://` daemon parity).

## What it is (and is not)

| Is | Is not |
|----|--------|
| **Arks Core** Git-compatible CLI + **Arks Serve** self-hosted forge | An agent framework, IDE, or orchestrator |
| Same filesystem `.git` in Git-compatible mode | A parallel proprietary object store for day-to-day Git work |
| Alias-ready argv (`git` / `gh` / `arks` personalities) | A warranty that every obscure Git/`gh` flag ships today |
| Single binary `arks` (Core, Hub, Serve, Daemon, Agent) | Separate `arks-hub`, `arks-daemon`, or `arks-agent` binaries |
| Scoped leases + verified high-concurrency modes | "All races fixed" marketing |

> [!IMPORTANT]
> Public copy separates **Verified** (backed by clean-room Docker receipts) from **Partial** or host-advisory surfaces. This site does not invent PASS results or blanket "faster than Git" slogans. See [Completeness](../completion/).

## Priorities

| Priority | Meaning |
|----------|---------|
| **Compatibility first** | Honor documented Git object, ref, index, pack, protocol, and CLI semantics |
| **Performance second** | Faster and more parallel paths only inside that standards envelope; measured receipts live on [Performance](../performance/) |

## Naming

- **Product / crate / CLI binary**: `arks`
- **Tagline**: **arks for Git**
- **Working expansion**: **Agent Revision Kinetic System**
- **Capability family (same single `arks` binary):** **Arks Core** (drop-in Git CLI & leases), **Arks Kinetic** (opt-in dual-plane stacks, undo & workspaces on `v2.0`), **Arks Hub** (flat forge client), **Arks Serve** (self-hosted forge), and **Arks Daemon** (`git://` daemon).
- Drop-in usage works via shell alias (`alias git=arks`) or PATH shim (`arks shim install`).

## Next

[Getting started](../getting-started/) [Quickstart & migration](../quickstart-migration/) [Completeness](../completion/) [CLI personality](../cli-personality/) [Arks Serve](../self-host/) [Concurrent sessions](../concurrent-sessions/)
