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

Full working-tree clones waste disk space and I/O when dozens of agents touch a 50,000-file repo at once. Arks Kinetic (`K-Scale`) gives each session either a single-directory virtual lane (`arks lane`) or an isolated workspace (`arks workspace` / `arks worktree`) backed by **one shared `.git` object store**. Snapshot and graph costs scale with the files you actually edit.

## Choosing single-path lanes vs isolated workspaces

| Model | Backing mechanism | Best for | Status |
|-------|-------------------|----------|--------|
| **Virtual Lanes (`arks lane`)** | Per-lane file/hunk manifests in `.git/arks/kinetic/lanes/` projected onto one checkout | Same-directory multi-tasking sharing one IDE/LSP and `target/` cache (`ARKS_LANE=<name>`, `arks lease acquire --lane <name>`) | **Active `v2.0` target** (under rollout; not yet clean-room verified) |
| **Linked Worktrees (`arks worktree` / `--colocate`)** | Standard `.git/worktrees/<id>` unified with `K-Journal` workspace views | Standard Git tools needing a separate physical directory visible in `arks sl` | **Unified `v2.0` target** (`arks ws spawn --colocate` verified; `arks worktree` unification under rollout; no-op when Kinetic is disabled) |
| **Tier 1A (`--in-memory`)** | Zero-disk overlay directly over `arks-store` | Automated agents, speculative edits, CI bots that never need OS files on disk | **Default in `arks`** (clean-room verified at 80 concurrent agents on 50k files) |
| **Tier 1B (`--cow --profile`)** | OS-native copy-on-write / reflink (`FICLONE`, `clonefile`, ReFS) + sparse profiles (plus opt-in `--share-cache`) | Parallel compilers, builds, and agents that need isolated directories for conflicting manifests | **Default in `arks`** (baseline `--cow --profile` clean-room verified at 20 agents; opt-in `--share-cache` under `v2.0` rollout) |
| **Tier 3 (`dirstate-v2` + watcher)** | Hierarchical Merkle working-copy state + cross-platform FS watcher | `O(changed files)` status and snapshotting in large physical checkouts | **Default in `arks`** (clean-room verified) |
| **Tier 2 (`--vfs`)** | Optional pure-Rust `arks-vfs` (`VirtualTreeFs` + FUSE v7 / loopback NFSv3 codecs) | Demand-paged virtual working trees on hosts with kernel VFS support | **Opt-in (`--features vfs`)** — keeps default static musl builds minimal; Windows ProjFS remains a **future track** |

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

# Opt into shared build/package cache mapping inside a CoW workspace (disabled by default):
arks ws spawn agent-03 --cow --profile core --share-cache
arks ws spawn agent-04 --cow --profile web --share-cache=target,node_modules

# Spawn a colocated linked worktree workspace or register via standard `arks worktree`:
arks ws spawn agent-w1 --colocate --from main
arks worktree add ../wt-hotfix -b hotfix/cache main
arks sl --json
arks worktree remove ../wt-hotfix
arks worktree prune

# Inspect incremental status, list active workspaces, and tear down cleanly:
arks workspace scan agent-02 --json
arks workspace list --json
arks workspace remove agent-01 --json
arks ws rm agent-02
```

Pass `--keep-files` to `arks workspace remove` (`arks ws rm`) to unregister a workspace while keeping its files on disk.

### Unified `worktree` / `ws` & opt-in `--share-cache` boundaries

- **Classic-repo no-op safety:** When Kinetic mode is disabled (or under `git` personality), `arks worktree add|remove|prune` behaves purely like stock Git and never creates `.git/arks/kinetic/` sidecars. When Kinetic mode is enabled, `arks worktree` and `arks ws spawn --colocate` share the same workspace registry so `arks sl` displays virtual lanes, linked worktrees, and CoW / in-memory workspaces together.
- **Opt-in `--share-cache` isolation:** CoW workspaces keep build caches isolated by default. Passing `--share-cache` (or `--share-cache=<relpath,...>`) maps designated cache directories (such as `target`, `.cargo`, or `node_modules`) to a repo-scoped shared cache root while rejecting `..` traversal, absolute/drive prefixes, and symlink escapes.
- **Package-manager workspaces under `--share-cache`:** When `node_modules` holds workspace-package links (for example `node_modules/@x/lib -> ../../packages/lib` in a bun, pnpm, yarn, or npm workspace), the spawned workspace gets a real `node_modules` directory. Third-party packages are linked from the shared cache, and each workspace package is linked to the spawned workspace's own checkout, so an edit made there is what that workspace loads. Packages installed into the shared cache later are picked up by workspaces spawned afterwards.

### Single-path lanes vs isolated workspaces

For disjoint edits inside one folder where sharing a live IDE, LSP, and `target/` directory avoids rebuilds, prefer `arks lane` + `ARKS_LANE=<name>` + `arks lease acquire --lane <name>`:

```bash
arks lane create feat-api --intent "add endpoint"
ARKS_LANE=feat-api arks lease acquire --path crates/arks-server --lane feat-api --holder agent-05 --ttl 300 --json
arks lane commit feat-api -m "feat(server): add health endpoint"
```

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
> **Host boundary honesty:** Standard Docker clean-room containers do not expose `/dev/fuse` (`dev_fuse_kernel_mount_available: false`). Clean-room suites verify `VirtualTreeFs` projection, FUSE v7 wire framing, CoW helpers, the watcher, and `--features vfs` builds. Live kernel `/dev/fuse` mounts stay host-gated on Linux/macOS hosts with VFS support, and a native **Windows Projected File System (`ProjFS`)** backend remains a **future R&D track** outside the current `v2.0` release scope. See [Limits](../limits/).

## Clean-room verification receipts

The receipts below cover the baseline `K-Scale` suites (`--in-memory`, `--cow --profile`, `K-DAG`, `dirstate-v2`, and `--features vfs` builds/codecs); newer `arks lane`, `arks worktree` unification, and `--share-cache` extensions do not yet have clean-room receipts:

| Scale workload | Docker clean-room result | Receipt |
|----------------|--------------------------|---------|
| **100 concurrent agent workspaces** | 80 Tier 1A in-memory + 20 Tier 1B CoW agents on a **50,000-file** repo; `0` contamination, `0` disk leaks, `0` lost journal ops, `git fsck` PASS. | [100-agent receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129170000-v200-g44-100agent-workspace-scale/receipt.json) |
| **100k-commit graph & `dirstate-v2`** | **100,000** commits, **20,000** `O(1)` ancestry queries, Merkle `O(changed)` scan, `arks-vfs` codec + `--features vfs` build PASS. | [100k graph receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129170500-v200-g45-monorepo-kdag-scale/receipt.json) |

## Next

[Arks Kinetic overview](../kinetic/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/) [Built-in Agent Skills](../agent-skills/) [Performance](../performance/)
