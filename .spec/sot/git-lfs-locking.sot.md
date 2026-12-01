---
id: sot:root/git-lfs-locking
title: arks serve Git LFS File Locking API
status: active
created: 2026-12-01T05:50:00Z
updated: 2026-12-01T05:50:00Z
tags: [lfs, locking, git-compat, serve, dual-line]
verify: manual
rel:
  depends_on:
    - sot:root/git-compat-surface
    - sot:root/lease-concurrency-intent
    - sot:root/identity-and-access
    - sot:root/product-verification-clean-room
  governs:
    - crates/arks-server/src/lfs.rs
---

# arks serve Git LFS File Locking API

Version **0.1.0**. Server-side implementation contract for the Git LFS File Locking API on
`arks serve`, lockstep on `v1.0` and `v2.0`. Wire behavior comes only from the git-lfs project
documentation; nothing here invents LFS semantics. Status is honest; no Verified wording without
a clean-room receipt per [[sot:root/product-verification-clean-room]].

## 1. Primary sources

- git-lfs File Locking API — https://github.com/git-lfs/git-lfs/blob/main/docs/api/locking.md
- git-lfs Batch API (media type, authentication) — https://github.com/git-lfs/git-lfs/blob/main/docs/api/batch.md
- git-lfs server discovery — https://github.com/git-lfs/git-lfs/blob/main/docs/api/server-discovery.md

## 2. Boundary with leases

An LFS lock is a path-level advisory lock defined by git-lfs and consumed by `git lfs lock`,
`git lfs unlock`, `git lfs locks`, and the pre-push verify call. An arks lease
([[sot:root/lease-concurrency-intent]]) is a separate arks concept. The two stores are distinct;
neither creates, releases, or implies the other.

## 3. Requirements

| ID | Requirement | Status |
|---|---|---|
| LFSL-1 | `POST <repo>.git/info/lfs/locks` creates a lock `{path, ref?}`; 201 with `{lock: {id, path, locked_at, owner: {name}}}`; an existing lock on the path → 409 with the existing lock. | Missing |
| LFSL-2 | `GET <repo>.git/info/lfs/locks` lists locks with `path`, `id`, `refspec`, `cursor`, `limit` filters and `next_cursor`. | Missing |
| LFSL-3 | `POST <repo>.git/info/lfs/locks/verify` returns `{ours, theirs, next_cursor}` for the authenticated user. | Missing |
| LFSL-4 | `POST <repo>.git/info/lfs/locks/:id/unlock` with `{force?}`; owner may unlock; `force` requires repository admin; otherwise 403. | Missing |
| LFSL-5 | Requests and responses use `application/vnd.git-lfs+json`; authentication and authorization match the existing LFS batch endpoint (read for list, write for create/verify/unlock). | Missing |
| LFSL-6 | Locks persist atomically per repository (`lfs_locks.json`, sibling atomic write). | Missing |
| LFSL-7 | Receive-pack rejects updates that modify a path locked by another user only when the repository opts in to lock enforcement; default is advisory, matching git-lfs client-side behavior. | Missing |
| LFSL-8 | Existing LFS batch, upload, and download wire behavior is unchanged. | Implemented (guard test required) |

## 4. Verification

- Unit tests for each endpoint shape and status code.
- Interop gate candidate recorded as **Open** in [[sot:root/interop-test-matrix]]: stock
  `git lfs lock` / `unlock` / `locks` / push verify against a clean-room `arks serve`.
