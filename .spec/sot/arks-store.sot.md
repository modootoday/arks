---
id: sot:root/arks-store
title: arks-store unit
status: active
created: 2026-11-08T09:26:51Z
updated: 2026-12-29T00:00:00Z
tags: [m2, unit, store, facade, ring-4, restart, celir-index]
verify: manual
rel:
  governs: [crates/arks-store]
  depends_on: [sot:root/storage-celir-boundary, adr:root/20261110052030, sot:root/celir-index-dual-path, sot:root/crate-architecture, sot:root/program-roadmap, plan:root/20261108090647, sot:root/arks-object, evidence:root/20261108185319]
  evidence: [evidence:root/20261108190033]
---

# arks-store unit

Version **0.6.1**. Unit SoT for Ring 4 Git-first object-store facade ([[plan:root/20261108090647]], M2 Phase S). Under [[sot:root/program-roadmap]] **v0.3.1**, M2 restart / re-verify after M1 re-prove ([[evidence:root/20261108185319]]) is carried by [[evidence:root/20261108190033]]; prior [[evidence:root/20261108093059]] remains **historical / non-carrying alone**. CELIR dual-path: [[sot:root/storage-celir-boundary]] v0.8.1 + [[adr:root/20261110052030]] + companion [[sot:root/celir-index-dual-path]]. Additive **pack-aware read + pack ingest** supports M15/M14 clone paths without exploding every received pack to loose.

## Rule

1. **Facade trait:** `ObjectStore` with associated `Error` and `put` / `get` / `exists` using [[sot:root/arks-object]] `RawObject`, [[sot:root/arks-hash]] `ObjectFormat`, and [[sot:root/arks-oid]] `Oid`. ObjectStore surface MUST stay Git-first — **MUST NOT** implement put/get/exists via CELIR ([[sot:root/storage-celir-boundary]]).
2. **M2 backends:** `MemoryObjectStore` for host-advisory unit tests. **`FilesystemGitStore`** implements the same trait for Git objects under an `objects/` root: loose via [[sot:root/arks-object]] `write_loose` / `read_loose`, plus **additive** `objects/pack/pack-*.{pack,idx}` read (lazy decode) and `ingest_pack_bytes` write ([gitformat-pack](https://git-scm.com/docs/gitformat-pack) / gitrepository-layout). Missing objects MUST surface as `StoreError::NotFound` for `get`. **The empty tree is known without being stored:** in both backends `get`, `exists` and the visitor and session read paths answer a tree of size 0 for `4b825dc642cb6eb9a060e54bf8d69288fbee4904` (SHA-1) and `6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321` (SHA-256), as [git-cat-file](https://git-scm.com/docs/git-cat-file) does (runs of git 2.43.0 and 2.56.1). The empty blob is not known that way. `is_stored` and the lists of objects tell only what is there: [git-fsck](https://git-scm.com/docs/git-fsck) reports `missing tree`, and what copies objects MUST take the empty tree along.
3. **No CELIR.** The crate has no CELIR feature, module or dependency ([[adr:root/20261119200000]]; the former optional `celir-index` feature is withdrawn).
4. **No `gix`** and no product-path `git` subprocess ([[adr:root/20261108083507]]).
5. **Out of scope (this unit):** refs/index/repo layout; MIDX/`.rev` product claims; CELIR ObjectStore; porcelain CLI for CELIR indexes; M3+ porcelain orchestration.
6. **Re-scan on miss (#957).** `FilesystemGitStore` opens `objects/pack` lazily and keeps its pack readers for the life of the store, while another process (`git gc`, `git repack -ad`, a concurrent fetch) may move an object from a loose file or an old pack into a new pack. When a lookup (`get`, `exists`, and the shared/visitor/first-parent/session read paths) misses in the loaded packs and the loose store, the store MUST compare the `.pack` + `.idx` pairs currently in `objects/pack` with the set it loaded, and when they differ MUST drop its pack readers, multi-pack-index view, and loose-directory caches, load the packs again, and repeat the lookup once before it reports `StoreError::NotFound`. This follows Git, which re-prepares its packed store on a miss (`reprepare_packed_git`; [git-gc](https://git-scm.com/docs/git-gc), [git-repack](https://git-scm.com/docs/git-repack)). When the set is unchanged no reload happens, so a lookup of an object that is absent costs at most one directory listing of `objects/pack`. A read session that snapshotted the pack set falls back to the store's own lookup on a miss.

## Why

Routing object I/O through a small facade keeps Ring 1 types free of layout details and lets M2 exit gates (G10) target one trait while the filesystem Git backend remains stock-Git interchangeable for the claimed loose-object subset. Keeping `celir-index` default-off preserves the default Cargo graph while allowing an honest indexing-service dual-path.

## Verification

1. Host `cargo test -p arks-store` — **advisory** (facade + FS unit tests).
2. Clean-room **G10** objects-subset (`verify/gates/g010-store-facade` + `run-g010-store-facade.sh`) with **G1** regression green — **authoritative**; carrying receipt under v0.3.1: [[evidence:root/20261108190033]] ([[plan:root/20261108090647]], [[sot:root/interop-test-matrix]], `verify/matrices/matrix-m002-clean-room-g0-g1-g10.md`).
3. `spec check` clean for this SoT.
4. `cargo check -p arks-store --all-features` shows no `celir-*` edge and needs no sibling tree; no `gix` / gitoxide.

**Prior (non-carrying alone):** [[evidence:root/20261108093059]] — historical gap-fill input under v0.3.1.
