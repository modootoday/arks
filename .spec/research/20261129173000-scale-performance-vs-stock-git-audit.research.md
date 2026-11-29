---
id: research:root/20261129173000
title: Scale performance audit vs stock Git across wide monorepos and deep commit histories
status: active
created: 2026-11-29T17:30:00Z
updated: 2026-11-29T17:30:00Z
tags:
  - research
  - performance
  - scale
  - monorepo
  - pack-index
  - delta-compression
  - cache-tree
  - commit-graph
verify: manual
rel:
  depends_on:
    - sot:root/clean-room-journey-compare
    - sot:root/git-compat-surface
    - sot:root/core-object-model
    - sot:root/stress-overload-verification
    - sot:root/product-verification-clean-room
---

# Scale performance audit vs stock Git across wide monorepos and deep commit histories

Advisory host-side diagnostic audit (tip `27c31c5`, `target/release/arks` `1.2.0` vs stock `git 2.43.0`)
evaluating where `arks` lags stock Git on realistic **large-scale** repositories beyond the 19 small/medium
clean-room journeys (where `arks` already achieves `19/19` at `0.17x–0.50x`).

> Authoritative product performance claims require clean-room Docker receipts per
> [[sot:root/product-verification-clean-room]]. Host timings below serve strictly as diagnostic
> baseline to prioritize engineering waves and will be re-measured inside a dedicated Docker cgroup
> scale benchmark harness (`verify/bench/scale_bench.py`).

## 1. Empirical 24-workload benchmark matrix (advisory host probe)

Two synthetic fixtures were generated identically for `arks` and stock `git`:
- **Suite A — 10,002-file Monorepo:** 100 packages x 100 files + 4,000-line `xdiff` fixture + `2 MiB` binary payload (loose and repacked).
- **Suite B — 1,000-commit Deep History:** 1,000 sequential commits touching 200 files, packed via `git repack -ad`.

### Suite A: 10,002-file Monorepo

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | Status | Notes |
|---|---:|---:|---:|---|---|
| `add .` (10k initial) | 1,963.5 | 747.3 | **0.38x** | Faster | Already beats Git |
| `commit` (10k initial) | 192.7 | 35.0 | **0.18x** | Faster | Already beats Git |
| `commit` (incremental) | 52.0 | 27.5 | **0.53x** | Faster | Already beats Git |
| `clone --no-hardlinks` (10k full) | 437.1 | 267.8 | **0.61x** | Faster | Already beats Git |
| `ls-files` (10k) | 12.6 | 14.2 | 1.12x | Slower | Minor index read/write overhead |
| `add .` (incremental 71 files) | 52.9 | 65.9 | 1.25x | Slower | Full worktree walk + single-thread stat |
| `grep` literal (10k files) | 134.5 | 172.4 | 1.28x | Slower | Buffers all 10k files in RAM, single-threaded |
| `diff` full (50 dirty + 4k xdiff) | 34.4 | 52.8 | 1.54x | Slower | Single-threaded `lstat()` + index SHA-1CD verify |
| `fsck --full` (10k packed) | 84.6 | 132.8 | 1.57x | Slower | Repeated object lookups + single-threaded |
| `status --porcelain` (dirty, loose) | 33.7 | 59.1 | 1.76x | Slower | Missing `TREE` cache-tree + single-threaded `lstat()` |
| `diff --stat` (50 dirty + 4k xdiff) | 25.6 | 45.6 | 1.78x | Slower | Single-threaded `lstat()` + index checksum |
| `status --porcelain` (clean, loose) | 29.2 | 57.9 | 1.98x | Slower | Flattens full `HEAD` tree + single-threaded `lstat()` |
| `checkout main` (10k worktree) | 45.1 | 137.2 | **3.04x** | Slower | Full-pack decode + flattens both trees + zeroed stat |
| `checkout HEAD~1` (10k worktree) | 43.0 | 147.6 | **3.43x** | Slower | Full-pack decode + flattens both trees + zeroed stat |
| `status --porcelain` (clean, packed) | 27.2 | 103.0 | **3.79x** | Slower | Eager full-pack decode on first tree read |
| `repack -ad` (10k loose) | 188.2 | 769.8 | **4.09x** | Slower | Single-threaded undeltified deflate (`1,487 KB` vs `1,330 KB`) |

### Suite B: 1,000-commit Deep History (packed)

| Workload | Stock Git (ms) | `arks` (ms) | Ratio (`arks`/`git`) | Status | Notes |
|---|---:|---:|---:|---|---|
| `blame` (50 touches) | 26.7 | 116.5 | **4.37x** | Slower | Eager full-pack decode + full-tree walk |
| `log -- path` (1,000 commits) | 24.4 | 179.3 | **7.36x** | Slower | Flattens entire tree per commit + full-pack decode |
| `rev-list --count HEAD` | 9.4 | 69.3 | **7.38x** | Slower | Eager full-pack decode + ignores `commit-graph` |
| `repack -ad` (1,000 commits) | 75.3 | 574.5 | **7.63x** | Slower | **8.7x pack bloat** (`5,607 KB` vs `645 KB`): undeltified! |
| `diff --stat HEAD~500 HEAD` | 8.0 | 63.2 | **7.94x** | Slower | Eager full-pack decode + full-tree flatten |
| `show --stat HEAD~250` | 6.4 | 64.5 | **10.15x** | Slower | Eager full-pack decode + full-tree flatten |
| `log -n 50 --oneline` | 5.0 | 113.0 | **22.46x** | Slower | Walks all 1,000 commits before `.take(50)` + `abbrev_hex` + full-pack decode |
| `log --oneline` (all 1,000) | 19.4 | 1,005.6 | **51.73x** | Slower | `abbrev_hex` re-reads & linear-scans `.idx` 1,000 times! |

## 2. Verified code-level root causes (ranked by impact)

### RC-1 (Critical / Architectural): Eager full-pack decode on first object read (`3.0x–22.5x` + OOM cliff)
- **Location:** `crates/arks-store/src/fs.rs:439-473` (`FilesystemGitStore::load_packs_if_needed`), `crates/arks-pack/src/idx/decode.rs:12-90`.
- **Cause:** `FilesystemGitStore` never uses `.idx` files for random-access lookup. On the first packed object read, it calls `fs::read()` on every `.pack` file in `objects/pack/` and runs `DecodedPack::decode()`, inflating, delta-reconstructing, and SHA-1CD-hashing **100% of repository objects into RAM**.
- **Risk:** Beyond causing a `45–60 ms` cliff on small packed repos (`status`, `checkout`, `show`, `diff`, `log`, `rev-list`, `blame`), this scales `O(total_repo_bytes)` in CPU and RAM and will OOM on multi-hundred-MB production repos.
- **Primary Git standard:** `gitformat-pack` (`.idx` v2 256-entry fanout table + sorted OID table + 4/8-byte pack offset table; `O(log(N/256))` lookup + single-entry seek/inflate + bounded delta-base cache).

### RC-2 (Critical): `abbrev_hex()` re-reads and linear-scans every `.idx` on every OID (`51.7x`)
- **Location:** `crates/arks/src/cmd/shared.rs:366-420` (`abbrev_hex`, `resolve_abbrev`).
- **Cause:** For every single commit emitted by `log --oneline` (or `for-each-ref`, `status`, `stash`, `rebase`), `abbrev_hex` calls `fs::read_dir(objects/<xx>)`, `fs::read_dir(objects/pack)`, `fs::read(*.idx)`, `PackIndex::decode()`, and linear-scans every OID with `ent.oid.to_hex().starts_with(&p)` (heap-allocating a 40-char `String` per object per commit).
- **Primary Git standard:** `gitrevisions(7)` / `core.abbrev` — binary search sorted OID bytes via the cached `.idx` fanout table (`O(log(N/256))` and zero allocations per lookup) plus per-bucket cached loose prefixes.

### RC-3 (Critical): `cmd_repack` writes completely undeltified packs & single-threaded delta/deflate (`7.6x` slower, `8.7x` pack bloat)
- **Location:** `crates/arks/src/cmd/maint.rs:145,607-760` (`cmd_repack`, `run_repack`), `crates/arks/src/cmd/pack_objects.rs:849-960` (`find_deltas`, `write_packs`), `crates/arks-pack/src/delta.rs:255-314` (`delta::create`), `crates/arks-pack/src/writer.rs:71-125`.
- **Cause:**
  1. `run_repack` bypasses `pack_objects` deltification entirely ("packs are written undeltified"), producing `5,607 KB` vs stock Git's `645 KB` (`8.7x` bloat) on 1,000 commits.
  2. Even inside `pack_objects`, `delta::create()` rebuilds a fresh `HashMap<u64, Vec<usize>>` over `base` on every `(base, target)` pair (`window=10` = 10x redundant index rebuilds), runs single-threaded (ignoring `--threads`), and `PackWriter` zlib-deflates serially instead of parallelizing deflate and reusing raw pack/loose compressed streams when undeltified.
- **Primary Git standard:** `git-pack-objects(1)`, `git-repack(1)`, `gitformat-pack` (`OBJ_OFS_DELTA`, sliding window by type/name-hash/size, cached base delta index, multi-threaded delta search & deflate).

### RC-4 (High): `revwalk` ignores `max_count` early termination, flattens full trees for pathspecs, and does not read `commit-graph` (`7.4x–22.5x`)
- **Location:** `crates/arks/src/cmd/revwalk.rs:767-860,1051,1232,1303`, `crates/arks/src/cmd/commit_graph.rs`.
- **Cause:**
  1. `raw_walk` traverses all commits back to root before `.take(o.max_count)` is applied.
  2. Pathspec filtering (`log -- <path>`) calls `arks_repo::flatten_tree` on the entire repository tree for every commit instead of descending only pathspec-matching tree entries and short-circuiting equal subtree OIDs.
  3. `commit_graph.rs` already writes valid Git `objects/info/commit-graph` files, but `revwalk` never reads them (`O(1)` parent/date/root-tree lookup without inflating commit objects).
- **Primary Git standard:** `gitformat-commit-graph`, `git-rev-list(1)` (history simplification + commit-graph generation numbers).

### RC-5 (High): Missing `TREE` (cache-tree) extension, single-threaded `lstat()` preload, full-tree diff/checkout flattening, and zeroed Unix stat in `switch_tree` (`1.5x–3.8x`)
- **Location:** `crates/arks/src/cmd/status_report.rs:84-169`, `crates/arks/src/cmd/switch_tree.rs:86-245`, `crates/arks/src/cmd/diff_cmd.rs:261-295`, `crates/arks-index/src/index.rs`, `crates/arks-index/src/checksum.rs`.
- **Cause:**
  1. `status_report::collect` always calls `head_blob_map(repo)` (flattening 10,002 paths into a `HashMap`) instead of using the standard Git `TREE` cache-tree index extension (`gitformat-index` §Cache tree) to skip unchanged subtrees in `O(1)`.
  2. `status_report::collect` and `diff_cmd` issue 10,002 `symlink_metadata()` calls sequentially instead of parallelizing with `std::thread::scope` (matching stock Git's `core.preloadIndex=true` default).
  3. `switch_tree::two_way_switch` flattens both `H` and `T` completely (ignoring identical subtree OIDs), writes `dev: 0, ino: 0, uid: 0, gid: 0` into the index (breaking `diff` stat-cache after checkout!), and drops index extensions.
  4. `diffcore::sources::tree_sides` flattens both trees completely for `diff A B` instead of recursively skipping equal subtree OIDs (`if oid_a == oid_b { continue; }`).
  5. `arks-index/src/checksum.rs` hashes the full `.git/index` trailer using software `sha1collisiondetection` instead of hardware-accelerated `sha1` (`asm`), whereas `OBJ-004` collision detection is scoped to Git object OIDs (`blobs`/`trees`/`commits`/`tags`).
- **Primary Git standard:** `gitformat-index` (`TREE` cache-tree extension), `git-config(1)` (`core.preloadIndex`), `git-read-tree(1)` (two-tree merge skipping identical subtrees).

### RC-6 (Medium): Full-RAM single-threaded `grep`, incremental `add`, and single-threaded `fsck` (`1.25x–1.57x`)
- **Location:** `crates/arks/src/cmd/grep.rs:815-855`, `crates/arks/src/cmd/core.rs:924-1010`, `crates/arks/src/cmd/inspect.rs:194-260`.
- **Cause:**
  1. `cmd_grep` loads all 10,002 files into `Vec<Source>` in RAM before searching a single byte, runs single-threaded, and lacks a fast literal prefilter (`memchr`-style scan).
  2. `cmd_add` (`add .` incremental) collects untracked files with an empty `indexed` set (scanning all 10k tracked files twice) and sorts/dedups 20,000 strings before single-threaded stat classification.
  3. `cmd_fsck` verifies packed objects single-threaded and performs redundant `get_object` lookups during the connectivity pass.

## 3. Non-goals & compatibility invariants

- **Standards first:** Every optimization MUST follow documented Git formats (`gitformat-pack`, `gitformat-index`, `gitformat-commit-graph`) and remain 100% byte-interchangeable with stock Git (`git fsck --full --strict`, `git verify-pack`, `git commit-graph verify`).
- **OBJ-004 preserved:** `sha1collisiondetection` MUST remain enabled for all Git object OID computations (`arks-hash` / `arks-object`).
- **Zero forbidden deps:** No `gix`, no CELIR, no `git`/`gh` subprocesses on product paths, `#![forbid(unsafe_code)]` preserved where present, MSRV `1.88` respected.
- **No blanket slogans:** All public surface updates MUST report scoped, Docker cgroup-measured receipts with exact fixture descriptions.
