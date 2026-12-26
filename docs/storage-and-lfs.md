---
title: Reftable & native LFS
description: Pure-Rust Git Reftable v1/v2 ref backend and native Git LFS v1 client and server with zero external git-lfs subprocesses
nav_order: 46
sections:
  - reftable
  - canonical-layout
  - lfs-client
  - lfs-server
  - honesty
  - {c: cta, name: next}
---

# Reftable & native LFS

`arks` includes a pure-Rust **Git Reftable v1/v2** reference backend and a **native Git LFS v1** client and server, eliminating external `git-lfs` subprocesses while keeping full round-trip compatibility with stock Git.

## Git Reftable backend (`arks refs`)

![Classic Files Ref-Store vs Pure-Rust Reftable v1/v2](../assets/diagrams/reftable-vs-files.svg)

Traditional loose/packed `.git/refs` directories suffer from filesystem contention and slow case-insensitive lookups in repositories with thousands of branches or tags. `arks` implements the Git Reftable specification natively:

- **Formats:** `REFT` v1 (SHA-1) and v2 (SHA-256) reader and writer
- **Indexing & compaction:** Prefix compression, 3-byte `restart_offset` binary search, zlib-compressed reflog blocks, IEEE CRC-32 footer verification, atomic `tables.list` + `tables.list.lock` transactions, and geometric factor-2 compaction
- **Transparent dispatch:** `arks` automatically detects and reads/writes `files` or `reftable` repositories

```bash
# Migrate an existing repository from files to reftable:
arks refs migrate --ref-format=reftable

# Verify reftable table integrity and CRC-32 footers:
arks refs verify

# Migrate back to classic files format anytime:
arks refs migrate --ref-format=files
```

`files ↔ reftable` round-trip migration is verified against stock `git fsck` in the Docker clean-room suite.

**Packfile & index engine (`v1.3.0`):** Alongside Reftable, `arks` uses a safe-Rust (`#![forbid(unsafe_code)]`) random-access `.idx` v2 `PackReader` with 64 KiB demand-paged chunks, reusable flat-table `DeltaIndex` + `OBJ_OFS_DELTA` multi-threaded `repack` (`0.98×` stock Git pack size on 1,000 commits), and Git-standard `TREE` cache-tree index extensions with parallel `preload-index` — while preserving `sha1collisiondetection` on all Git object OIDs. See [Performance](../performance/).

## Canonical `.git/arks/` layout & Zero-Coercion invariant

Following `gitrepository-layout(5)`, `arks` isolates all internal state under a single version-free vendor root (`.git/arks/`) instead of scattering dotfiles across `.git/`, and **never** bumps `core.repositoryformatversion` or injects custom `extensions.*` into `.git/config`. Stock `git` always reads, writes, `fsck`s, and pushes the repo natively.

| Scope | Canonical path | Responsibility | Compatibility |
|-------|----------------|----------------|---------------|
| Shared (`$GIT_COMMON_DIR`) | `arks/kinetic/` | `format`, `meta/` (`ChangeUid`), `journal/`, `conflicts/`, `dag/`, `workspaces/`, `attestations/` | Clean cutover (`v2.0`) |
| Shared (`$GIT_COMMON_DIR`) | `arks/leases/` | `durable.json` (`v1.x` resource leases), `intent.json` (Kinetic path/change leases), `server/` | Reads `v1.x` `leases.json` & `arks-leases/` |
| Shared (`$GIT_COMMON_DIR`) | `arks/forge/` | `arks serve` `store.json`, `audit.jsonl`, `authorized_keys`, `dav-locks/`, `artifacts/`, `backups/` | Reads `v1.x` `arks-forge/` & `arks-dav-locks/` |
| Shared (`$GIT_COMMON_DIR`) | `arks/locks/`, `arks/sync/`, `arks/state/` | `ref-gate.lock`, portable `refs/notes/arks/*` sync state, `bundle-uris`, `hooks-swap` | Reads `v1.x` `arks-bundle-uris` & `hooks/.arks-hooks-swap` |
| Worktree (`$GIT_DIR`) | `arks/state/` | Per-worktree `fsm-transition` marker (isolated across linked worktrees) | Reads `v1.x` `.arks-fsm-transition` |
| Worktree (`$GIT_DIR`) | `BISECT_*`, `refs/bisect/*` | Bisect state, in the files Git keeps: `git` and `arks` go on with the same bisect | `bisect reset` ends a bisect an earlier `arks` left in `arks-bisect/` or `arks/state/bisect/` |

- **Single-root security & off-ramp boundary:** `arks-hub` forks exclude `.git/arks/` (plus legacy `v1.x` paths) in one boundary so credentials, sessions, locks, and Kinetic state never leak across forks. `arks kinetic disable --purge` removes `.git/arks/kinetic/` and local `refs/arks/keep/*` while leaving `.git/objects/` and `.git/refs/heads/` untouched. See [Arks Kinetic](../kinetic/) and [Workspaces & monorepo scale](../kinetic-workspaces/).

## Native Git LFS v1 client (`arks lfs`)

`arks` handles Git LFS pointers, local content-addressed storage, clean/smudge filters, and HTTP transfers directly in Rust with **zero external `git-lfs` binary required**:

- Canonical LFS v1 pointer parsing and generation
- Streaming SHA-256 storage under `.git/lfs/objects/{aa}/{bb}/{oid}`
- In-process `filter=lfs` clean/smudge and long-running `filter-process` (pkt-line v2)
- Batch API and Basic Transfer client over HTTP/HTTPS

```bash
arks lfs track "*.bin"
arks add model.bin .gitattributes
arks commit -m "Track binary asset with native LFS"
arks lfs push origin main
arks lfs pull
```

## Native Git LFS server (`arks serve`)

`arks serve` serves Git LFS endpoints out of the box alongside Smart HTTP Git:

| Endpoint | Purpose |
|----------|---------|
| `POST /info/lfs/objects/batch` | Negotiate upload/download object actions |
| `PUT /info/lfs/objects/{oid}` | Streaming SHA-256 verified upload (enforces write auth `401` and archived-repo `403` guard) |
| `GET /info/lfs/objects/{oid}` | Authenticated object download (enforces private-repo `401` visibility) |
| `POST /info/lfs/verify` | Verify uploaded object size and digest |

Pass `--no-lfs` to `arks serve` if you want to disable the embedded LFS server.

## Honesty

Both `files ↔ reftable` round-trips and native LFS Batch/object round-trips (including `PUT /info/lfs/*` auth and archived guards) are verified in the Docker clean-room suite. See [Completeness](../completion/).

## Next

[History & maintenance](../history-and-maintenance/) [Self-host](../self-host/) [Workflows](../workflows/) [Git vs arks](../git-vs-arks/)
