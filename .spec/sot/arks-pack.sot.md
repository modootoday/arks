---
id: sot:root/arks-pack
title: arks-pack unit
status: active
created: 2026-11-08T10:12:00Z
updated: 2026-12-01T08:52:00Z
tags: [m4, unit, pack, idx, midx, bitmap, streaming, ring-2, phase-p]
verify: manual
rel:
  governs: [crates/arks-pack]
  depends_on:
    - sot:root/program-roadmap
    - plan:root/20261108090649
    - sot:root/git-compat-surface
    - sot:root/core-object-model
    - sot:root/crate-architecture
    - sot:root/arks-hash
    - sot:root/arks-oid
    - sot:root/arks-object
    - research:root/20261108071913
    - adr:root/20261108083507
    - evidence:root/20261108191033
  evidence: [evidence:root/20261108103610]
---

# arks-pack unit

Version 0.2.0. Unit SoT for Ring 2 pack + idx + MIDX + EWAH bitmap codec ([[plan:root/20261108090649]], M4 Phase P under [[sot:root/program-roadmap]] **v0.3.1**, extended for streaming pack emission, directory-aware `--name-hash-version=2`, and read-path `MIDX`/`.bitmap`/`.rev` verification). Formats from [gitformat-pack](https://git-scm.com/docs/gitformat-pack), [gitformat-chunk](https://git-scm.com/docs/gitformat-chunk), and [git-pack-objects](https://git-scm.com/docs/git-pack-objects) via [[research:root/20261108071913]]. Paths: `$GIT_DIR/objects/pack/{pack-*.{pack,idx,rev,bitmap},multi-pack-index}` per [gitrepository-layout](https://git-scm.com/docs/gitrepository-layout).

**Entry:** M3 exit proven — [[evidence:root/20261108191033]].

## Rule

1. **Public surface:** pack decode/encode, idx v2 decode/encode/view, streaming pack writer (`StreamingPackWriter<W: Write>`), delta codec, name-hash v1/v2 (`NameHashVersion`), `MultiPackIndex` (`MIDX` v1 read-path), and EWAH v1 `.bitmap` / `RIDX` `.rev` read-path (`PackBitmap`, `RevIndexView`, `BitmapIndex`). Prefer modular `pack` / `idx` / `delta` / `midx` / `bitmap` / `name_hash` / `error` layout ([[sot:root/structural-conventions]]).
2. **Claimed decode subset (MUST):**
   - Pack **version 2** (`PACK` + version + object count + entries + trailer checksum).
   - Object types: `OBJ_COMMIT` (1), `OBJ_TREE` (2), `OBJ_BLOB` (3), `OBJ_TAG` (4), `OBJ_OFS_DELTA` (6), `OBJ_REF_DELTA` (7). Refuse type 0 and reserved type 5.
   - zlib-compressed undeltified payloads; OFS/REF delta apply per gitformat-pack (base + size encodings; copy/insert instructions).
   - Idx **version 2** (`\377tOc` magic, fanout, names, CRCs, 4-byte offsets, optional 8-byte large-offset table, trailers).
   - **Multi-pack-index (`MIDX` v1)** per gitformat-pack & gitformat-chunk (`MIDX`, `PNAM`, `OIDF`, `OIDL`, `OOFF`, optional `LOFF`/`RIDX`, strict container checksum; fail-closed on incremental MIDX chains or corruption so callers fall back cleanly to `.idx` v2).
   - **Reachability `.bitmap` (EWAH v1) & `.rev` (`RIDX` v1)** per gitformat-pack (`BITM` v1, full-DAG flag, strict trailing checksum, bounded iterative XOR-chain resolution, optional hash-cache `HSHC`, fail-closed fallback on corrupt/missing bitmaps).
   - Object format **SHA-1** and **SHA-256** (OID width via [[sot:root/arks-oid]] / [[sot:root/arks-hash]]).
   - Reconstructed object OID MUST match `type SP size NUL` + payload hashing ([[sot:root/arks-object]] / gitformat-loose).
3. **Claimed encode subset:**
   - Write **pack version 2** supporting undeltified, `OBJ_OFS_DELTA`, and `OBJ_REF_DELTA` entries via both in-memory `PackWriter` and bounded-RAM `StreamingPackWriter<W: Write>` (incremental container trailer checksum; optional `finish_patching_count` for seekable sinks when count is finalized after streaming).
   - Support `NameHashVersion::V1` and directory-aware `NameHashVersion::V2` (`--name-hash-version=2` / `pack.nameHashVersion`) for delta window locality.
   - Write matching **idx version 2** (CRC32 of each packed object entry; offsets; trailers).
   - Pack trailer and idx trailers MUST use the repository object-format hash.
4. **MUST NOT invent** pack/idx/MIDX/bitmap/rev bytes, type codes, delta instructions, or trailer rules. Primary only: gitformat-pack, gitformat-chunk, and git-pack-objects.
5. **No `gix`** and no product-path `git` subprocess ([[adr:root/20261108083507]]). Stock Git is clean-room oracle only.
6. **Out of scope:** pack version 3; incremental multi-layer MIDX chains (`num_base_files > 0`, fail-closed fallback to `.idx` v2); pseudo-merge bitmap synthesis; CLI porcelain; remotes; CELIR; leases.

## Why

Pack/idx interchange is the bridge from loose-object M1–M3 stores to protocol transfer and later remotes. Isolating a standards-cited decode (+ minimal undeltified encode) in `arks-pack` unlocks **G4** without pulling Wave L porcelain or M6 remotes into Phase P.

## Verification

1. Host (advisory): `CARGO_BUILD_JOBS=2 cargo test -p arks-pack`.
2. Clean-room **G4** `pack-local-roundtrip` (`verify/matrices/matrix-m004-clean-room-pack-protocol.md`, `verify/gates/g004-pack-idx-roundtrip`) vs in-image stock Git — authoritative; carrying receipt: [[evidence:root/20261108103610]]. Host green alone is not product-verified ([[sot:root/product-verification-clean-room]], [[sot:root/interop-test-matrix]]).
3. `spec check` clean for this SoT.
4. Workspace `cargo metadata` shows no `gix` / gitoxide edge on `arks-pack`.
