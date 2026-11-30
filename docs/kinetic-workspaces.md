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

When dozens of developers or autonomous agents work against a 50,000-file repository at once, full working-tree clones multiply disk usage and I/O wait. Kinetic Mode's **`K-Scale`** layer gives every session an isolated workspace backed by a **single shared `.git` object store** while keeping snapshot and graph costs proportional to the files you actually touch.

## Four-tier workspace model

| Tier | Backing mechanism | Best for | Shipping status |
|------|-------------------|----------|-----------------|
| **Tier 1A (`--in-memory`)** | Zero-disk overlay directly over `arks-store` | Automated agents, speculative edits, CI bots that never need OS files on disk | **Default in `arks`** (clean-room verified at 80 concurrent agents on 50k files) |
| **Tier 1B (`--cow --profile`)** | OS-native copy-on-write / reflink (`FICLONE`, `clonefile`, ReFS) + sparse profiles | Parallel compilers, builds, and agents that require real filesystem paths for a focused directory slice | **Default in `arks`** (clean-room verified at 20 concurrent agents with profile inheritance) |
| **Tier 3 (`dirstate-v2` + watcher)** | Hierarchical Merkle working-copy state + cross-platform FS watcher | `O(changed files)` status and snapshotting in large physical checkouts | **Default in `arks`** (clean-room verified) |
| **Tier 2 (`--vfs`)** | Optional pure-Rust `arks-vfs` (`VirtualTreeFs` + FUSE v7 frame codec) | Demand-paged virtual working trees on hosts with kernel VFS support | **Opt-in (`--features vfs`)** — preserves minimal static musl builds by default |

## Managing workspaces with `arks workspace` (alias `arks ws`)

Every workspace shares one `.git/objects/` store and records mutations cleanly into the lock-free `K-Journal`. Both `arks workspace <subcmd>`, the shorthand `arks ws <subcmd>`, and the umbrella form `arks kinetic workspace <subcmd>` are 100% equivalent:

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

Pass `--keep-files` to `arks workspace remove` (`arks ws rm`) if you want to unregister a workspace while preserving its directory on disk.

## Versioned sparse profiles (`.arks/profiles/*.toml`)

Define reusable sparse workspace slices in `.arks/profiles/` and compose them via profile inheritance:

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

## Monorepo `K-DAG` & Merkle `dirstate-v2`

- **Segmented `K-DAG` index:** Assigns interval labels across commit history so ancestry checks (`is_ancestor`, merge-base selection, and Revset evaluation) operate in `O(1)` without full graph walks. Verified in Docker clean-room across **100,000 commits** and **20,000 ancestry queries**.
- **Hierarchical Merkle `dirstate-v2`:** Hashes directory subtrees incrementally so status and snapshot scans skip unchanged subtrees in `O(changed files)` rather than stat-scanning every tracked path.

## Optional `arks-vfs` (`--features vfs`) & honest host boundary

The `arks-vfs` crate provides a clean-room pure-Rust virtual tree projection (`VirtualTreeFs`), FUSE v7 wire frame dispatch, OS reflink/CoW helper, and filesystem watcher. It is gated behind Cargo feature `--features vfs` so standard static Linux musl binaries ship with zero kernel FUSE dependencies:

```bash
cargo build -p arks --release --features vfs
```

> [!NOTE]
> **Host boundary honesty:** Standard Docker clean-room containers do not expose `/dev/fuse` (`dev_fuse_kernel_mount_available: false`). The clean-room suite verifies `VirtualTreeFs` projection, FUSE v7 wire framing, CoW/reflink helpers, the watcher, and `--features vfs` compilation; live kernel `/dev/fuse` mounts remain host-gated on Linux/macOS/Windows environments with VFS support enabled. See [Limits](../limits/).

## Clean-room verification receipts

| Scale workload | Docker clean-room result | Receipt |
|----------------|--------------------------|---------|
| **100 concurrent agent workspaces** | 80 Tier 1A in-memory + 20 Tier 1B CoW sparse-profile agents on a **50,000-file** repo; `0` cross-workspace contamination, `0` teardown disk leaks, `0` `K-Journal` lost ops, `git fsck --full --strict` PASS | [100-agent workspace receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129170000-v200-g44-100agent-workspace-scale/receipt.json) |
| **100k-commit `K-DAG` & `dirstate-v2`** | **100,000** synthetic commits, **20,000** `O(1)` ancestry queries, Merkle `O(changed)` incremental scan, `arks-vfs` codec + `--features vfs` build PASS | [monorepo K-DAG receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129170500-v200-g45-monorepo-kdag-scale/receipt.json) |

## Next

[Kinetic Mode overview](../kinetic/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/) [Concurrent sessions](../concurrent-sessions/) [Performance](../performance/)
