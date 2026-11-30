---
id: plan:root/20261129173500
title: Scale performance parity and superiority plan vs stock Git (Waves P1–P5)
status: completed
created: 2026-11-29T17:35:00Z
updated: 2026-11-29T20:23:00Z
tags:
  - plan
  - performance
  - scale
  - monorepo
  - pack-index
  - delta-compression
  - cache-tree
  - commit-graph
  - goal-directive
verify: manual
rel:
  depends_on:
    - research:root/20261129173000
    - sot:root/clean-room-journey-compare
    - sot:root/git-compat-surface
    - sot:root/core-object-model
    - sot:root/product-verification-clean-room
    - sot:root/public-surface
    - sot:root/stress-overload-verification
---

# Scale performance parity and superiority plan vs stock Git (Waves P1–P5)

Normative execution plan for eliminating every measured scale slowdown where `arks` trails stock
Git across **10,002-file monorepos** and **1,000-commit packed histories** (documented in
[[research:root/20261129173000]]), verified inside a reproducible Docker cgroup benchmark harness
and promoted to `.spec/evidence/` and public docs.

## Target acceptance bar (Docker cgroup authoritative)

Run inside Docker cgroup (`--cpus=2 --memory=768m --memory-swap=768m`) comparing `target/release/arks`
against stock `git` across a deterministic 24-workload scale benchmark suite (`verify/bench/scale_bench.py`):

1. **Zero catastrophic outliers:** **0 / 24** workloads above `1.20x` stock Git wall-clock (eliminating all current `1.5x–51.7x` slowdowns).
2. **Majority faster than stock Git:** At least **20 / 24** scale workloads at or below **`1.00x`** stock Git wall-clock, with overall geometric mean across all 24 workloads **`<= 0.75x`**.
3. **Pack compression parity:** `repack -ad` pack size on the 1,000-commit deep history within **`<= 1.25x`** of stock Git (down from `8.7x` bloat: `5,607 KB` vs `645 KB`), verified by `git verify-pack -v` and `git fsck --full --strict`.
4. **Bounded memory:** Peak child RSS on both 10k monorepo and 1,000-commit history stays strictly `< 256 MiB`, and single-object packed reads (`log -n 50`, `show`) scale `O(touched_objects)` rather than `O(total_pack_bytes)`.
5. **Zero regressions:** Existing 19-journey clean-room suite, `S1`–`S6` Docker stress suite (`open_findings_count == 0`), full 18-crate `cargo test --workspace`, `clippy --all-targets -- -D warnings`, MSRV `1.88`, and `public-surface-drift-check.py --strict` remain 100% GREEN.

---

## Execution waves (Bottom-Up, One Concern per PR, Spec-First)

### Wave P0 — Reproducible Docker Scale Benchmark Harness (`Lane: L-verify`)
- Add `verify/bench/scale_bench.py` + `verify/bench/run-scale-docker.sh` + `verify/bench/promote-scale-receipt.py` emitting schema `arks-scale-bench/v1` (`receipt.json`, `report.md`) inside Docker cgroup (`--cpus=2 --memory=768m`).
- Covers all 24 workloads across Suite A (10,002-file monorepo, loose & packed) and Suite B (1,000-commit packed deep history), recording median wall-clock (`arks` vs stock `git`), ratio, pack size (KB), peak RSS, and post-run `git fsck --full --strict` + `git verify-pack` parity.
- Capture and promote the immutable Docker baseline receipt under `.spec/evidence/<ts>-v1-2-0-scale-bench-baseline/`.

### Wave P1 — Random-Access `.idx` v2 Pack Reader & Cached `abbrev_hex` (`Lane: L-core`)
Eliminates **RC-1** (`3.0x–22.5x` packed cliff + OOM risk) and **RC-2** (`51.7x` `log --oneline`).
1. **`crates/arks-pack`:** Add zero-copy `PackIndexView` (validating header/fanout once, binary-searching sorted OIDs in `O(log(N/256))` directly over raw bytes, plus `find_prefix(hex_prefix)` returning up to 2 matching OIDs) and random-access `PackReader::read_at(offset)` resolving a single object + its `OFS_DELTA`/`REF_DELTA` chain on demand with a bounded delta-base cache.
2. **`crates/arks-store` (`FilesystemGitStore`):** Replace eager `load_packs_if_needed()` full-pack decode with lazy `.idx` + random-access `.pack` lookup (`Arc<PackHandle>` opened once per pack, using `std::os::unix::fs::FileExt::read_exact_at` / Windows `seek_read` without `unsafe`!). Retain fast full-pack RAM cache for fresh `ingest_pack_bytes_deferred` clone path.
3. **`crates/arks` (`shared::abbrev_hex`):** Cache pack index views and per-bucket loose object prefixes on `Repository` (or thread-local/repo-scoped cache) and use `PackIndexView::find_prefix` (`O(log(N/256))`, zero String allocations).
4. **Tests:** Unit + interop tests verifying random-access decode of `OBJ_COMMIT`/`OBJ_TREE`/`OBJ_BLOB`/`OBJ_TAG`/`OBJ_OFS_DELTA`/`OBJ_REF_DELTA` (including deep delta chains & multi-pack repos) matches `DecodedPack::decode` byte-for-byte, plus `abbrev_hex` uniqueness tests.
5. **Expected impact:** `log --oneline (1000)` `51.7x -> <= 0.8x`; `show`/`diff HEAD~500`/`rev-list`/`status (packed)` drop by `4x–15x`.

### Wave P2 — Deltified, Multi-Threaded `repack` & `pack-objects` (`Lane: L-core`)
Eliminates **RC-3** (`7.6x` slower & `8.7x` bloated packs on `repack -ad`).
1. **`crates/arks-pack/src/delta.rs`:** Separate reusable `DeltaIndex::build(base: &[u8])` from `DeltaIndex::create_delta(target, max_size)` so sliding window `window=10` builds each base index **once** instead of `10x`, using a flat open-addressed hash table / `Vec` instead of `HashMap<u64, Vec<usize>>`.
2. **`crates/arks/src/cmd/pack_objects.rs` & `crates/arks/src/cmd/maint.rs`:**
   - Route `run_repack` through shared deltifying pack assembly (`OBJ_OFS_DELTA`, default `window=10`, `depth=50`) instead of writing undeltified packs.
   - Parallelize object reading, delta search (partitioned by `(kind, name_hash)` groups via `std::thread::scope`), and per-entry zlib deflate across CPU cores (honoring `--threads`).
   - Fast-path reuse of raw already-compressed loose object deflate streams when writing undeltified objects (skipping redundant inflate+re-deflate on `repack -ad` of 10k loose objects!).
3. **Tests:** Round-trip verification against `git verify-pack -v` and `git fsck --full --strict`, plus pack-size regression test asserting >= 5x compression on multi-revision history.
4. **Expected impact:** `repack -ad (1000 commits)` pack size `5,607 KB -> ~650 KB` and wall-clock `7.63x -> <= 0.9x`; `repack -ad (10k loose)` `4.09x -> <= 0.9x`.

### Wave P3 — Fast `revwalk` Early-Stop, Pathspec Subtree Pruning & `commit-graph` Acceleration (`Lane: L-cli`)
Eliminates **RC-4** (`7.4x–22.5x` on `log -n`, `log -- path`, `rev-list`, `blame`, `diff A B`).
1. **`crates/arks/src/cmd/revwalk.rs`:**
   - Early-terminate `raw_walk` once `max_count` commits are emitted (when `--reverse` / `--topo-order` / global sort is not required) so `log -n 50` reads ~50 commits instead of the entire history.
   - Replace `flatten_tree` in pathspec filtering (`log -- <path>`) with targeted subtree descent matching only pathspec prefixes and comparing subtree/blob OIDs directly (`O(tree_depth)` instead of `O(total_files)`).
   - Load `objects/info/commit-graph` (and split chain) when present via `commit_graph.rs` for zero-inflate parent/timestamp/root-tree lookups during `rev-list` and `log`.
2. **`crates/arks/src/cmd/diffcore/` & `crates/arks/src/cmd/blame.rs`:**
   - Add recursive tree-to-tree diff (`diff_trees(repo, tree_a, tree_b)`) that skips equal subtree OIDs (`if oid_a == oid_b { continue; }`) for `diff A B` and `show --stat`.
   - Use targeted single-path tree lookup in `blame` instead of flattening full trees per commit.
3. **Tests:** Parity tests vs stock Git on `log -n`, `log -- <path>`, `log --follow`, `rev-list --count`, `diff A B`, and `blame` (with and without `commit-graph`).
4. **Expected impact:** `log -n 50`, `log -- path`, `rev-list --count`, `show`, `diff HEAD~500 HEAD`, and `blame` all `<= 0.9x` stock Git.

### Wave P4 — Monorepo `TREE` Cache-Tree Extension, Parallel `preload-index`, Fast `checkout` & Container SHA-1 (`Lane: L-core` / `L-cli`)
Eliminates **RC-5** (`1.5x–3.4x` on 10k `status`, `diff`, `checkout`, `ls-files`).
1. **`crates/arks-index`:**
   - Implement Git-standard `TREE` (cache-tree) extension read/write (`gitformat-index` §Cache tree), written by `commit` and `switch_tree` and invalidated cleanly on index mutation.
   - Use hardware-accelerated `sha1` (`asm` feature already in `Cargo.toml`) strictly for `.git/index`, `.pack`, `.idx`, and `commit-graph` file trailer checksums — **keeping `sha1collisiondetection` untouched for all Git object OIDs (`OBJ-004`)**.
2. **`crates/arks/src/cmd/status_report.rs` & `diff_cmd.rs`:**
   - Short-circuit `head_blob_map` via valid `TREE` cache-tree when root tree OID == `HEAD` tree OID (0 tree reads on clean worktree!).
   - Parallelize `symlink_metadata()` stat checks across index entry chunks using `std::thread::scope` (matching stock Git's `core.preloadIndex=true`), and eliminate `HashSet<String>` 10k cloning by using binary search on sorted `index.entries` or `HashSet<&str>`.
3. **`crates/arks/src/cmd/switch_tree.rs`:**
   - Diff `H` vs `T` recursively skipping identical subtree OIDs (`O(changed_files)` instead of `O(total_files)`).
   - Populate real Unix `dev`/`ino`/`uid`/`gid` in updated `IndexEntry` rows (fixing the zero-stat bug after `checkout`), preserve/rebuild `TREE` cache-tree, and avoid re-statting unchanged paths in `carried_changes`.
4. **Tests:** Interop tests verifying `TREE` cache-tree produced by `arks` passes stock `git fsck --full --strict` & `git status`, and checkout populates valid Unix stat cache.
5. **Expected impact:** `status` (clean/dirty, loose/packed), `diff --stat`, `diff`, `checkout`, and `ls-files` all `<= 0.9x` stock Git on 10,002 files.

### Wave P5 — Streaming Parallel `grep`, Fast Incremental `add`, Parallel `fsck`, Final Docker Verification & Public Surface Sync (`Lane: L-cli` / `L-verify`)
Eliminates **RC-6** (`1.25x–1.57x` on `grep`, incremental `add`, `fsck`) and converges all 24 workloads.
1. **`crates/arks/src/cmd/grep.rs`:** Stream files per worker thread via `std::thread::scope` (ordered output merge, no full-repo `Vec<Source>` RAM buffering) and add a fast fixed-string byte prefilter before line splitting.
2. **`crates/arks/src/cmd/core.rs` (`cmd_add`):** Pass the real `indexed` set into `collect_untracked` on directory args (eliminating duplicate 10k path scans) and parallelize stat classification on large path lists.
3. **`crates/arks/src/cmd/inspect.rs` (`cmd_fsck`):** Stream packed verification directly via `PackReader` / parallel chunk verification without double `get_object` lookups.
4. **Final authoritative convergence loop:**
   - Rebuild `target/release/arks`, run full Docker cgroup `verify/bench/run-scale-docker.sh` (all 24 workloads) AND full Docker cgroup `S1`–`S6` stress suite (`verify/stress/run-stress-docker.sh --profile overload --memory 512m`).
   - If ANY workload still exceeds `1.20x` or `< 20/24` beat `1.00x`, profile and fix iteratively until every target bar passes.
   - Promote final Docker scale receipt under `.spec/evidence/`, generate `docs/_data/charts/scale-bench-*.yml`, update `docs/performance.md`, `docs/resilience.md`, `docs/index.md`, `README.md`, pass `public-surface-drift-check.py --strict` and full GitHub Actions CI + GitHub Pages deploy.

## Non-negotiable guardrails

1. **Standards compatibility first:** Every pack, `.idx`, `TREE` cache-tree, and `commit-graph` written by `arks` MUST pass stock `git fsck --full --strict` / `git verify-pack` / `git commit-graph verify`.
2. **OBJ-004 collision detection preserved** on all Git object OID hashes.
3. **Zero `gix`, zero CELIR, zero `git`/`gh` subprocesses, MSRV `1.88`, `#![forbid(unsafe_code)]` preserved.**
4. **English-only in repo** (zero Hangul in `.spec/`, `docs/`, `verify/`, `crates/`, commits, PRs); Korean briefings for owner chat only.
5. **Docker clean-room authoritative:** Never promote host timings as verified public claims; all published numbers come from `in_docker: true` receipts.

---

## Execution convergence & final verification

All waves **P0–P5** were executed bottom-up and verified in Docker cgroup (`--cpus=2 --memory=768m --memory-swap=768m`, stock Git `2.43.0` oracle, `arks 1.2.0`):

| Wave | Scope | PR | `<= 1.00x` Git | `> 1.20x` Git | Geomean | 1k Pack Ratio | Peak RSS |
|---|---|---|---:|---:|---:|---:|---:|
| **P0** | Benchmark harness & baseline | `#250` | 4 / 24 | 18 | `3.011x` | `8.68x` | `66.1 MiB` |
| **P1** | Zero-copy `.idx` v2 `PackReader` & cached OID prefix search | `#251` | 8 / 24 | 13 | `1.724x` | `8.60x` | `46.8 MiB` |
| **P2** | Reusable `DeltaIndex`, parallel deflate, pack reuse | `#254` | 10 / 24 | 12 | `1.470x` | `0.98x` | `24.1 MiB` |
| **P3** | `revwalk` early-stop, `CommitGraphIndex`, `CommitLite`, subtree pruning | `#256` | 12 / 24 | 7 | `1.126x` | `0.98x` | `22.9 MiB` |
| **P4** | `TREE` cache-tree, parallel `preload-index`, O(changed) `switch_tree`, container SHA-1 | `#258` | 15 / 24 | 5 | `0.866x` | `0.98x` | `21.5 MiB` |
| **P5** | Streaming parallel `grep`, parallel `add`, single-pass `fsck`, 64 KiB chunked `PackReader`, hardware `ring` container SHA-1 | Wave P5 | **22 / 24** | **0** | **`0.697x`** | **`0.98x`** | **`21.9 MiB`** |

- **Authoritative final scale receipt:** `.spec/evidence/20261129201620-v1-2-0-scale-bench-final/{receipt.json,report.md}` (`--assert-targets` exit `0`; `16/16` Suite A and `6/8` Suite B `<= 1.00x`, max workload ratio `1.03x`, `git fsck --full --strict` + `git verify-pack` PASS).
- **Overload stress regression (`S1`–`S6`, `--memory 512m`):** **6 / 6 PASS**, `open_findings_count == 0`, `fd_delta == 0`, `0` lost updates, `S4` 10/10 monorepo operations faster than stock Git (`0.24x–0.92x`).
- **Public surface boundary:** Per explicit owner directive, public surface files (`docs/`, `docs/_data/charts/`, `README.md`) were left unmodified in Wave P5 (`promote-scale-receipt.py --skip-charts`) so the dedicated public-surface session can ingest `.spec/evidence/20261129201620-v1-2-0-scale-bench-final/` without merge conflicts.

