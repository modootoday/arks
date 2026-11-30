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
Developer / Agent Swarms
          │
          ▼
  ┌─────────────────────────────────────────┐
  │ Single binary: arks (20 default crates) │
  ├─────────────────────────────────────────┤
  │ git / gh personalities (drop-in)        │───┐
  │ Kinetic Mode (sl/undo/ws/sandbox/ui)    │───┼──▶ Standard .git on disk
  │ arks serve (HTTP/SSH/TLS/Forge/Kinetic) │   │    (+ .git/arks/v2/ sidecar)
  │ arks daemon (git://)                    │───┘            ▲
  └─────────────────────────────────────────┘                │ 100% git fsck pure
                                                             ▼
                                                        Stock Git
```

```bash
# Inspect your environment and start using arks on any Git repo:
arks doctor
arks status

# Optional: opt into Kinetic Mode per repository without changing .git/objects:
arks kinetic enable
arks sl
```

## Motive

In multi-agent orchestration, **tens to hundreds of concurrent sessions** share repositories. Commit, worktree, merge, checkout, and ref updates contend on locks and cap parallel throughput.

arks addresses that revision layer with **one engine and two modes**:
- **Classic Drop-In (default):** A native Rust Git/forge engine inside a standards-first envelope with product leases, ref-sharding, shared-index N-way coordination, and a **symmetric CLI** adoptable via shell alias or PATH shim.
- **Kinetic Mode (`v2.0`, opt-in):** Dual-plane `.git/arks/v2/` sidecar storage adding stable `ChangeUid`s, non-blocking algebraic conflicts, lock-free `K-Journal` undo, 100-agent in-memory/CoW workspaces (`arks ws`), atomic server-side `push --onto`, embedded Zero-Node `arks ui`, and attested swarm primitives (`arks sandbox` + `arks swarm integrate`). See [Kinetic Mode](../kinetic/).

## What it is (and is not)

| Is | Is not |
|----|--------|
| Git-compatible CLI + opt-in Kinetic Mode + self-hosted forge (`arks serve`) | An agent framework, IDE, or LLM orchestrator |
| Same filesystem `.git` object store (`git fsck --full --strict` pure) | A parallel proprietary object store or `.jjconflict-*` tree polluter |
| Alias-ready argv (`git` / `gh` / `arks` personalities) | A warranty that every obscure Git/`gh` flag ships today |
| Single binary `arks` (including `serve`, `ui`, `daemon`, `agent`) | Separate `arks-hub`, `arks-daemon`, or Node.js UI runtimes |
| Product leases, Kinetic workspaces & verified high-concurrency modes | "All races fixed" marketing |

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
- Drop-in usage works via shell alias (`alias git=arks`) or PATH shim (`arks shim install`).

## Next

[Kinetic Mode](../kinetic/) [Getting started](../getting-started/) [Quickstart & migration](../quickstart-migration/) [Completeness](../completion/) [CLI personality](../cli-personality/) [Self-host](../self-host/) [Concurrent sessions](../concurrent-sessions/)
