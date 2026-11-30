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
  │ Arks Core   (git drop-in + leases)      │───┐
  │ Arks Kinetic (sl/undo/ws/sandbox/ui)    │───┼──▶ Standard .git on disk
  │ Arks Hub    (gh-parity forge client)    │   │    (+ .git/arks/kinetic/ sidecar)
  │ Arks Serve  (HTTP/SSH/TLS/Forge/UI)     │   │            ▲
  │ Arks Daemon (git:// daemon parity)      │───┘            │ 100% git fsck pure
  └─────────────────────────────────────────┘                ▼
                                                        Stock Git
```

```bash
# Inspect your environment and start using Arks Core on any Git repo:
arks doctor
arks status

# Optional: opt into Arks Kinetic per repository without changing .git/objects:
arks kinetic enable
arks sl
```

## Motive

In multi-agent orchestration, **tens to hundreds of concurrent sessions** share repositories. Commit, worktree, merge, checkout, and ref updates contend on locks and cap parallel throughput.

**arks** addresses that revision layer with **one native binary** spanning five clear capabilities:
- **Arks Core (default):** A native Rust Git engine inside a standards-first envelope with scoped leases, ref-sharding, shared-index N-way coordination, and a **symmetric CLI** adoptable via shell alias (`alias git=arks`) or PATH shim.
- **Arks Kinetic (opt-in):** Dual-plane `.git/arks/kinetic/` sidecar storage adding stable `ChangeUid`s, non-blocking algebraic conflicts, lock-free `K-Journal` undo, portable `refs/notes/arks/meta` history (`arks history`), 100-agent in-memory/CoW workspaces (`arks ws`), atomic server-side `push --onto`, embedded Zero-Node `arks ui`, and attested swarm primitives (`arks sandbox` + `arks swarm integrate`). See [Arks Kinetic](../kinetic/).
- **Arks Hub, Arks Serve & Arks Daemon:** Flat `gh`-parity forge client commands (`arks pr`, `arks issue`, `arks auth`), a single-binary self-hosted forge (`arks serve`), and native `git://` daemon parity (`arks daemon`).

## What it is (and is not)

| Is | Is not |
|----|--------|
| **Arks Core** Git-compatible CLI + opt-in **Arks Kinetic** + **Arks Serve** | An agent framework, IDE, or LLM orchestrator |
| Same filesystem `.git` object store (`git fsck --full --strict` pure) | A parallel proprietary object store or `.jjconflict-*` tree polluter |
| Alias-ready argv (`git` / `gh` / `arks` personalities) | A warranty that every obscure Git/`gh` flag ships today |
| Single binary `arks` (Core, Kinetic, Hub, Serve, Daemon, Agent) | Separate `arks-hub`, `arks-daemon`, or Node.js UI runtimes |
| Scoped leases, Kinetic workspaces & verified high-concurrency modes | "All races fixed" marketing |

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
- **Capability family (same single `arks` binary):** **Arks Core** (drop-in Git CLI & leases), **Arks Kinetic** (opt-in dual-plane stacks, undo & workspaces), **Arks Hub** (flat forge client), **Arks Serve** (self-hosted forge), and **Arks Daemon** (`git://` daemon).
- Drop-in usage works via shell alias (`alias git=arks`) or PATH shim (`arks shim install`).

## Next

[Arks Kinetic](../kinetic/) [Getting started](../getting-started/) [Quickstart & migration](../quickstart-migration/) [Completeness](../completion/)
