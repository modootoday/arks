---
title: Workspaces & monorepo scale
description: Multi-agent Tier 1A in-memory workspaces, Tier 1B CoW sparse profiles, 100k-commit K-DAG, Merkle dirstate-v2, and optional arks-vfs
nav_order: 52
sections:
  - tiers
  - cli
  - profiles
  - monorepo
  - vfs
  - verification
  - {c: cta, name: next}
---

# Workspaces & monorepo scale

> [!NOTE]
> **v2.0 Next-Major Preview:** Arks Kinetic multi-tier workspaces, K-DAG, and `dirstate-v2` ship on the [`v2.0`](https://github.com/modootoday/arks/tree/v2.0) development line (not included in `1.x` GA).

Full working-tree clones waste disk space and I/O when dozens of agents touch a 50,000-file repo at once. Arks Kinetic (`K-Scale`) gives each session an isolated workspace backed by **one shared `.git` object store**. Snapshot and graph costs scale with the files you actually edit.

## Four-tier workspace model

| Tier | Backing mechanism | Best for | Shipping status |
|------|-------------------|----------|-----------------|
| **Tier 1A (`--in-memory`)** | Zero-disk overlay directly over `arks-store` | Automated agents, speculative edits, CI bots that never need OS files on disk | **Default in `arks`** (clean-room verified at 80 concurrent agents on 50k files) |
| **Tier 1B (`--cow --profile`)** | OS-native copy-on-write / reflink (`FICLONE`, `clonefile`, ReFS) + sparse profiles | Parallel compilers, builds, and agents that need real paths for one directory slice | **Default in `arks`** (clean-room verified at 20 concurrent agents with profile inheritance) |
| **Tier 3 (`dirstate-v2` + watcher)** | Hierarchical Merkle working-copy state + cross-platform FS watcher | `O(changed files)` status and snapshotting in large physical checkouts | **Default in `arks`** (clean-room verified) |
| **Tier 2 (`--vfs`)** | Optional pure-Rust `arks-vfs` (`VirtualTreeFs` + FUSE v7 frame codec) | Demand-paged virtual working trees on hosts with kernel VFS support | **Opt-in (`--features vfs`)** — keeps default static musl builds minimal |

## Managing workspaces with `arks workspace` (alias `arks ws`)

Every workspace shares one `.git/objects/` store and logs mutations into the lock-free operation journal (`K-Journal`). `arks workspace <subcmd>`, shorthand `arks ws <subcmd>`, and umbrella `arks kinetic workspace <subcmd>` are identical:

```bash
# Spawn a zero-disk Tier 1A in-memory workspace:
arks workspace spawn agent-01 --in-memory --from main

# Read, edit, diff, and commit directly inside the in-memory workspace:
arks workspace exec agent-01 --read Cargo.toml
arks workspace exec agent-01 --write src/lib.rs --content "pub fn version() -> u32 { 2 }\n"
arks workspace exec agent-01 --diff
arks workspace exec agent-01 --commit -m "feat: bump internal version" --json

# Spawn a Tier 1B copy-on-write workspace restricted to a sparse profile (using `ws` shorthand):
arks ws spawn agent-02 --cow --profile core

# Inspect incremental status, list active workspaces, and tear down cleanly:
arks workspace scan agent-02 --json
arks workspace list --json
arks workspace remove agent-01 --json
arks ws rm agent-02
```

Pass `--keep-files` to `arks workspace remove` (`arks ws rm`) to unregister a workspace while keeping its files on disk.

## Versioned sparse profiles (`.arks/profiles/*.toml`)

Define reusable sparse slices in `.arks/profiles/` and compose them via profile inheritance:

```toml
# .arks/profiles/core.toml
name = "core"
include = ["Cargo.toml", "Cargo.lock", "crates/arks-core/**", "crates/arks-store/**"]
exclude = ["target/**"]
```

Clone directly into a profiled sparse checkout:

```bash
arks clone --profile core https://example.com/org/monorepo.git
```

## Monorepo change graph & Merkle `dirstate-v2`

- **Segmented change-graph index (`K-DAG`):** Assigns interval labels across commit history so ancestry checks (`is_ancestor`, merge-base selection, and revset queries) run in `O(1)` without full walks. Verified in Docker across **100,000 commits** and **20,000 ancestry queries**.
- **Hierarchical Merkle `dirstate-v2`:** Hashes directory subtrees incrementally. Status and snapshot scans skip unchanged folders in `O(changed files)` instead of stat-scanning every tracked path.

## Optional `arks-vfs` (`--features vfs`) & honest host boundary

The `arks-vfs` crate provides a pure-Rust virtual tree projection (`VirtualTreeFs`), FUSE v7 frame codec, OS reflink helper, and filesystem watcher. It stays behind Cargo feature `--features vfs` so standard static Linux musl binaries ship with zero kernel FUSE dependencies:

```bash
cargo build -p arks --release --features vfs
```

> [!NOTE]
> **Host boundary honesty:** Standard Docker clean-room containers do not expose `/dev/fuse` (`dev_fuse_kernel_mount_available: false`). Clean-room suites verify `VirtualTreeFs` projection, FUSE v7 wire framing, CoW helpers, the watcher, and `--features vfs` builds. Live kernel `/dev/fuse` mounts stay host-gated on Linux/macOS/Windows hosts with VFS support. See [Limits](../limits/).

## Clean-room verification receipts

| Scale workload | Docker clean-room result | Receipt |
|----------------|--------------------------|---------|
| **100 concurrent agent workspaces** | 80 Tier 1A in-memory + 20 Tier 1B CoW agents on a **50,000-file** repo; `0` contamination, `0` disk leaks, `0` lost journal ops, `git fsck` PASS. | [100-agent receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129170000-v200-g44-100agent-workspace-scale/receipt.json) |
| **100k-commit graph & `dirstate-v2`** | **100,000** commits, **20,000** `O(1)` ancestry queries, Merkle `O(changed)` scan, `arks-vfs` codec + `--features vfs` build PASS. | [100k graph receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129170500-v200-g45-monorepo-kdag-scale/receipt.json) |

## Next

[Arks Kinetic overview](../kinetic/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/) [Performance](../performance/)
