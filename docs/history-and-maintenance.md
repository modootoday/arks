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

Keep large or busy repos packed and fast without blocking active sessions:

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

It honors `maintenance.lock` guards and runs safe `incremental-repack` so active writers never lose objects.

**Scale traversal & verification (`v1.3.0`):** History commands read `commit-graph` with early-stop and equal-subtree pruning (`log --oneline` over 1,000 commits in `13.1ms`, `0.71×` Git). Multi-threaded `repack -ad` writes `OBJ_OFS_DELTA` packs (`0.29×` wall-clock on 10k files), and `fsck --full` checks OIDs in parallel (`0.82×` Git). See [Performance](../performance/).

**Kinetic change graph & journal compaction (`v2.0`):** Kinetic Mode repos add an interval graph index (`K-DAG`) for `O(1)` ancestry lookups across 100k+ commits. Compact old journal entries anytime with `arks kinetic gc-journal --retain <n>`. See [Kinetic Mode](../kinetic/) and [Workspaces & monorepo scale](../kinetic-workspaces/).

## Native subtree management (`arks subtree`)

Embed and sync sub-repositories without external shell scripts:

```bash
# Add an external repository under a prefix:
arks subtree add --prefix=vendor/lib https://example.com/lib.git main --squash

# Pull upstream updates or split local changes back out:
arks subtree pull --prefix=vendor/lib https://example.com/lib.git main --squash
arks subtree split --prefix=vendor/lib -b lib-export
arks subtree push --prefix=vendor/lib https://example.com/lib.git main
```

Supports `add`, `merge`, `split`, `pull`, and `push` with standard `git-subtree-dir`, `git-subtree-mainline`, and `git-subtree-split` trailers.

## Next

[Reftable & native LFS](../storage-and-lfs/) [Workflows](../workflows/) [Concurrent sessions](../concurrent-sessions/) [Completeness](../completion/)
