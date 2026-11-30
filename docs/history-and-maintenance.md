---
title: History & maintenance
description: Worktree-free arks replay, race-safe arks maintenance, and native arks subtree workflows
nav_order: 47
sections:
  - replay
  - maintenance
  - subtree
  - {c: cta, name: next}
---

# History & maintenance

Beyond everyday porcelain, `arks` implements modern Git history rewriting and repository upkeep commands natively in Rust, tailored for unattended multi-session repositories.

## Worktree-free commit replay (`arks replay`)

`arks replay` replays commit ranges completely **in-memory** without touching the working tree or `.git/index`, making it safe to run concurrently alongside active edits or on bare repositories.

```bash
# Replay a topic branch onto main and emit ref-update commands:
arks replay --onto main main..feature

# Advance a branch ref directly (or print update-ref instructions):
arks replay --onto main --advance feature main..feature
arks replay --onto main --contained --ref-action=print main..feature
```

- Supports `--onto`, `--advance`, `--contained`, detached `HEAD` replay, and `--ref-action=update|print`.
- Fails closed with exit code `1` on merge conflicts without mutating the working tree or refs.
- Clean-room verified end-to-end against stock `git update-ref --stdin`.
- Everyday debugging and automation companions also include `arks bisect skip|reset` (with pathspec filtering) and machine-readable `arks lease --json`.

## Repository maintenance (`arks maintenance`)

Keep large or high-churn repositories packed and fast without racing active sessions:

```bash
# Run scheduled maintenance tasks once:
arks maintenance run

# Register / unregister repository for periodic maintenance:
arks maintenance register
arks maintenance unregister

# Start / stop background maintenance schedule:
arks maintenance start
arks maintenance stop
```

Honors `maintenance.lock` concurrency guards and performs race-safe `incremental-repack` so active writers do not lose objects.

**Scale traversal & verification (`v1.3.0`):** History commands read `objects/info/commit-graph` with `max_count` early-stop and equal-subtree-OID pruning (`log --oneline` across 1,000 packed commits in `13.1ms`, `0.71×` stock Git), `repack -ad` runs multi-threaded `OBJ_OFS_DELTA` compression (`0.29×` wall-clock on 10k loose files), and `fsck --full` runs single-pass parallel OID verification (`0.82×` Git). See [Performance](../performance/).

**Kinetic `K-DAG` & operation-journal compaction (`v2.0`):** Repositories using Kinetic Mode add a segmented interval `K-DAG` index for `O(1)` ancestry queries across 100k+ commits and bounded operation-log compaction via `arks kinetic gc-journal --retain <n>`. See [Kinetic Mode](../kinetic/) and [Workspaces & monorepo scale](../kinetic-workspaces/).

## Native subtree management (`arks subtree`)

Embed and synchronize sub-repositories without external shell scripts:

```bash
# Add an external repository under a prefix:
arks subtree add --prefix=vendor/lib https://example.com/lib.git main --squash

# Pull upstream updates or split local changes back out:
arks subtree pull --prefix=vendor/lib https://example.com/lib.git main --squash
arks subtree split --prefix=vendor/lib -b lib-export
arks subtree push --prefix=vendor/lib https://example.com/lib.git main
```

Supports `add`, `merge`, `split`, `pull`, and `push` with standard `git-subtree-dir`, `git-subtree-mainline`, and `git-subtree-split` trailers and topological DAG projection.

## Next

[Reftable & native LFS](../storage-and-lfs/) [Workflows](../workflows/) [Concurrent sessions](../concurrent-sessions/) [Completeness](../completion/)
