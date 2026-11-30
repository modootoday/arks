---
id: sot:root/arks-v2-kinetic-completeness-and-integrity-verification
title: arks v2.0 Kinetic Engine Completeness and Integrity R&D Verification SoT (G55-G60)
status: active
created: 2026-11-30T14:30:00Z
updated: 2026-11-30T21:10:00Z
tags: [sot, v2, kinetic, rd, integrity, completeness, crash-consistency, racy-git, algebraic-laws, differential-oracle, vfs, state-machine, clean-room]
verify: manual
rel:
  depends_on:
    - sot:root/arks-v2-nextgen-kinetic-architecture
    - sot:root/arks-repository-layout-and-history-preservation
    - sot:root/product-verification-clean-room
    - sot:root/git-compat-surface
    - sot:root/storage-celir-boundary
    - adr:root/20261129153000
    - adr:root/20261119200000
  governs:
    - crates/arks-kinetic/src/atomic.rs
    - crates/arks-kinetic/src/store.rs
    - crates/arks-kinetic/src/journal.rs
    - crates/arks-kinetic/src/dirstate_v2.rs
    - crates/arks-kinetic/src/snapshot.rs
    - crates/arks-kinetic/src/conflict.rs
    - crates/arks-kinetic/src/resolvers.rs
    - crates/arks-kinetic/src/absorb.rs
    - crates/arks-kinetic/src/dag.rs
    - crates/arks-revset/src/parser.rs
    - crates/arks-revset/src/optimizer.rs
    - crates/arks-revset/src/eval.rs
    - crates/arks-revset/src/fileset.rs
    - crates/arks-vfs/src/fuse_proto.rs
    - crates/arks-vfs/src/projection.rs
    - crates/arks-vfs/src/watcher.rs
    - crates/arks-vfs/src/lib.rs
    - .spec/plan/20261130143000-v200-kinetic-integrity-rd-program.plan.md
---

# `arks v2.0` Kinetic Engine Completeness & Integrity R&D Verification (`G55–G60`)

Version **0.2.0** (SoT document revision — **not** a Cargo or product release tag).

**Program status (normative): `G55–G60` CLEAN-ROOM VERIFIED ON `v2.0` R&D BRANCH — NOT SCHEDULED FOR RELEASE (LEVEL A2 OWNER-ONLY).**
Per owner directive, `v2.0` is an active research-and-development line. All six completeness and integrity gates **`G55–G60`** now pass inside Docker clean-room (`arks-verify-m1:0.1.0` `git version 2.39.5` + cgroup-isolated `arks-stress:latest` `--memory=1g --cpus=2`) per receipt `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` (`190/190` clean-room tests PASS, `0` `v1.x` regressions, `0/140` live OSV CVEs, `0` `G40` IP violations; live `/dev/fuse` kernel mounts remain honestly host-gated `dev_fuse_kernel_mount_available: false` inside unprivileged containers). Per §8 below, passing `G55–G60` certifies engine completeness and integrity but does **not** authorize promoting `v2.0` to `main`, bumping `Cargo.toml` (`1.3.0` frozen), tagging, or publishing to external registries without explicit Level A2 owner sign-off.

All existing `v1.x` and `v2.0` invariants remain strictly binding: single binary `arks`, `Apache-2.0 OR MIT` clean-room IP (zero GPL, zero `gix`, zero CELIR, zero `jj`/`sapling` source contamination), zero product `git`/`gh`/Python/Node subprocess spawns, `#![forbid(unsafe_code)]` everywhere except minimal `// SAFETY:`-proven OS FFI inside `crates/arks-vfs`, and 100% pure `.git` compatibility (`git fsck --full --strict`).

---

## 1. Fault Model & Adversarial Threat Assumptions

The Kinetic engine (`arks-kinetic`, `arks-revset`, `arks-vfs`, and CLI/server integration) MUST remain fail-closed and lossless under the following real-world failure modes:

1. **Process crash (`SIGKILL` / power loss) at any filesystem boundary:** crash between writing a temp file, `sync_all`, atomic `rename`, parent-directory `fsync`, or unlinking superseded head/temp entries MUST NEVER leave a silently corrupted canonical record, lost committed op, or unrecoverable repository.
2. **Disk corruption & torn metadata:** truncated JSON, partial writes, orphaned `.tmp` files, missing view/op targets, or arbitrary byte bitflips under `$GIT_COMMON_DIR/arks/kinetic/{ops,views,heads,meta,conflicts,attestations,workspaces,dag,dirstate}/` MUST fail closed with explicit diagnostics rather than panicking or silently overwriting healthy state.
3. **Multi-process concurrency & OS scheduler stalls:** concurrent `commit_op`, `converge_heads`, `undo`/`restore`, external `git` commands, and `gc_journal` under multi-second process pauses MUST NEVER prune an in-flight writer's `view` or `op` or lose committed history.
4. **Filesystem clock & stat-cache hazards:** coarse timestamp ticks (NTFS 15.6 ms, ext4 coarse tick), backward clock adjustments, same-tick same-length file rewrites ("racy-git"), and path type transitions (`file <-> symlink <-> dir <-> submodule`) MUST NEVER cause silently missed working-tree edits.
5. **Adversarial & pathological DAG / query inputs:** criss-cross multi-LCA merges, octopus merges, multi-root histories, shallow boundaries, divergent `ChangeUid`s, renamed/copied trees, deeply nested or malformed revset/fileset expressions, and cyclic parent pointers MUST terminate deterministically with zero panics and bounded memory/stack.

---

## 2. Gate `G55` — Storage Durability, Crash-Consistency & Epoch-Safe Lock-Free `K-Journal` GC

### 2.1 Normative requirements

1. **Explicit durability boundaries (`crates/arks-kinetic/src/atomic.rs`):**
   - `sync_parent_dir` MUST propagate real I/O errors on Unix (ignoring only benign `EINVAL`/`EROFS`/`EBADF` on filesystems that disallow directory fsync) instead of discarding `sync_all()` errors with `let _ = ...`.
   - Durable writes (`write_atomic_durable`, `write_content_addressed`) MUST enforce `write_all` -> `sync_all` -> atomic `rename` (with Windows retry backoff) -> `sync_parent_dir`, cleaning up temp files on error.
2. **Strict `K-Store` schema & integrity checks (`crates/arks-kinetic/src/store.rs`):**
   - Loading envelopes (`meta/`), conflict manifests (`conflicts/`), attestations (`attestations/`), workspaces (`workspaces/`), `K-DAG` snapshots, and `DirstateV2` caches MUST reject corrupt/truncated/malformed payloads fail-closed with descriptive `KineticError` variants.
   - `KineticStore::verify_integrity()` MUST audit all sidecar directories (`format`, `journal`, `meta`, `conflicts`, `attestations`, `workspaces`), detect orphaned `.tmp` artifacts, broken head/view/op links, and corrupt records, and support safe quarantine/cleanup of orphaned temp files without mutating committed history.
3. **Pin/Epoch-safe lock-free `gc_journal` (`crates/arks-kinetic/src/journal.rs`):**
   - `gc_journal` MUST NOT rely solely on a fixed wall-clock sleep drain to protect concurrent lock-free `commit_op` writers.
   - Every active `commit_op` MUST publish an active writer pin file under `$GIT_COMMON_DIR/arks/kinetic/journal/pins/<pid>-<seq>.pin` (recording PID + start timestamp + target parent/view/op IDs as acquired, cleaned up via RAII drop guard on exit).
   - `gc_journal` MUST inspect live `pins/` (reclaiming pins only when the owning PID is verified dead or stale beyond safety grace window), treat every active pin's referenced ops/views AND any file newer than the GC start fence as protected roots, and re-scan `heads/` + `pins/` immediately prior to unlinking any unreachable object.
   - Interrupted `commit_op` remnants (orphaned `.tmp` files, dangling head files pointing to missing ops) MUST be detected cleanly without breaking subsequent reads or writes.

### 2.2 Acceptance bar (`G55`)

- `crates/arks-kinetic/tests/g55_crash_and_corruption_integrity.rs` passes 100% in host and Docker clean-room:
  - Fault-injection matrix across `ops/`, `views/`, `heads/`, `meta/`, `conflicts/`, `attestations/`, `dirstate/` (truncation, bitflip, missing target, orphan `.tmp`): `0` panics, `0` silent corruptions, 100% fail-closed or lossless recovery.
  - Active-pin GC protection test proving a writer stalled for >200 ms across an active `gc_journal(retain=1)` NEVER loses its in-flight op, view, or parent chain.
  - Concurrent 32-process storm combining `commit_op`, `gc_journal`, `converge_heads`, and `undo`/`restore` with `0` lost committed ops and clean `verify_integrity()`.

---

## 3. Gate `G56` — `DirstateV2` Racy-Git Elimination, Full Stat Identity & Special-Entry Exactness

### 3.1 Normative requirements

1. **Full stat identity (`crates/arks-kinetic/src/dirstate_v2.rs`):**
   - Each cached entry MUST persist `(size, mtime_ns, ctime_ns, ino, dev, entry_kind, executable, content_sha256)` where `entry_kind` distinguishes `Regular`, `Symlink`, and `Gitlink` (`160000`).
   - Stat-cache hits MUST require equality across ALL stat identity fields (`size`, `mtime_ns`, `ctime_ns`, `ino`, `dev`, `entry_kind`, `executable`) PLUS racy-git cleanliness.
2. **Racy-git smudge guard:**
   - `DirstateV2` MUST record `scan_ts_ns` (high-resolution scan capture timestamp) alongside a configurable safety window (default >= 20 ms to cover NTFS 15.6 ms and Linux coarse clock ticks, plus future-timestamp protection when `mtime_ns > scan_ts_ns`).
   - Any entry whose `mtime_ns` or `ctime_ns` falls within `[scan_ts_ns - safety_window, +inf)` is treated as **racy/smudged** and MUST re-hash file/symlink content on the next incremental scan instead of trusting cached stat metadata.
3. **Special entries & type transitions (`crates/arks-kinetic/src/dirstate_v2.rs`, `snapshot.rs`):**
   - Symlinks (`120000`) MUST hash their link target bytes (never dereferencing target files); submodules (`160000` gitlinks) MUST be preserved without recursing into nested `.git` ODBs.
   - Type transitions (`regular <-> symlink <-> dir <-> gitlink`) MUST be detected identically in targeted `dirty_dir_hints` incremental scans and full scans.

### 3.2 Acceptance bar (`G56`)

- `crates/arks-kinetic/tests/g56_dirstate_racy_git_and_special_entries.rs` passes 100%:
  - Deterministic same-tick, same-length file rewrite (explicitly resetting `mtime` to match prior tick) is ALWAYS detected by `scan_incremental` (0 missed edits).
  - Executable-bit flips, `file <-> symlink <-> dir` transitions, submodule gitlinks, `.gitignore`/negation, `core.autocrlf`, and 1,000+ seeded random mutations satisfy `scan_incremental(dirty_hints) == build_full() == snapshot_working_copy` with `0` discrepancies.

---

## 4. Gate `G57` — `K-Merge` Algebraic Completeness, Rename/Copy Detection & Property Fuzzing

### 4.1 Normative requirements

1. **Clean-room deterministic rename/copy detection (`crates/arks-kinetic/src/conflict.rs`):**
   - Before treating unpaired path removals and additions as independent add/delete entries, `merge_trees_algebraic` MUST run deterministic rename/copy pairing:
     - Phase 1: exact blob OID match (100% similarity, deterministic lexicographic tie-breaking).
     - Phase 2: deterministic line/token similarity scoring (threshold >= 50% normalized similarity on non-binary blobs, deterministic best-match pairing).
   - MUST accurately handle `rename/modify` (auto-merging content at renamed destination), `rename/rename(1->2)` (structured algebraic conflict), `rename/rename(2->1)` (structured algebraic conflict), and `rename/delete` (structured modify/delete conflict), while keeping `.git` trees 100% free of `.jjconflict-*` artifacts.
2. **Criss-cross multi-LCA & rich conflict coverage (`conflict.rs`, `resolvers.rs`):**
   - Support recursive virtual-base construction (`merge_commits_with_lcas`) when two commits share multiple Lowest Common Ancestors (criss-cross merge DAGs).
   - Handle file/directory collisions, mode flips (`100644 <-> 100755`), symlinks (`120000`), submodules (`160000`), binary blobs, and nested conflict propagation cleanly under both `SameChangePolicy::Accept` and `SameChangePolicy::Conflict`.
3. **Rewrite safety (`crates/arks-kinetic/src/absorb.rs`, `crates/arks/src/cmd/kinetic/split_fold.rs`):**
   - `absorb`, `split`, and `fold` MUST preserve safety and fail-closed invariants across renamed files, adjacent multi-hunk edits, CRLF content, symlinks, pre-existing conflict manifests, and multi-parent commits.

### 4.2 Acceptance bar (`G57`)

- `crates/arks-kinetic/tests/g57_kmerge_algebraic_laws_and_renames.rs` passes 100%:
  - **10,000+ seeded property checks** verifying `ConflictExpr` commutativity, associativity, idempotency, inverse/revert cancellation (`A + B - B == A`), and `SameChangePolicy` laws.
  - Exhaustive rename/modify, rename/rename(1->2, 2->1), rename/delete, criss-cross multi-LCA, file/dir, mode, symlink, submodule, and binary conflict matrices.
  - Differential oracle proving clean 3-way & rename tree merges match stock `git merge-tree --write-tree` 100% (verified in Docker clean-room against `git 2.39.5`).

---

## 5. Gate `G58` — `K-DAG` & `arks-revset` Differential Equivalence, Zero-FN Bloom & 100k Scale

### 5.1 Normative requirements

1. **Incremental `K-DAG` integrity (`crates/arks-kinetic/src/dag.rs`):**
   - Support incremental delta append (`update_incremental`) + integrity verification (`verify_integrity`) with automatic fail-safe full rebuild on corrupted index files.
   - Guarantee exact reachability across octopus merges, criss-cross DAGs, multi-root histories, shallow boundaries, and 100,000-commit graphs.
   - Guarantee **zero false negatives** (`0 FN`) for changed-paths Bloom filters across nested directories, renames, and deletions.
2. **Hardened `arks-revset` & `fileset` (`crates/arks-revset/src/`):**
   - Enforce explicit AST nesting/recursion depth limits (fail-closed error, never stack overflow), cyclic parent guards in graph traversal, exact handling of ambiguous short OID prefixes, divergent `ChangeUid`s, unborn repositories, and special-character fileset globs.

### 5.2 Acceptance bar (`G58`)

- `crates/arks-revset/tests/g58_kdag_revset_differential_fuzz.rs` and `crates/arks-kinetic/tests/g58_kdag_oracle_and_scale.rs` pass 100%:
  - **5,000+ random revset & fileset ASTs** verifying `eval(optimize(ast)) == eval(ast) == brute_force_reference(ast)`.
  - Adversarial malformed/deeply-nested/cyclic fuzz corpus with `0` panics.
  - Random complex DAG oracle proving `K-DAG::update_incremental == K-DAG::build == BFS/DFS reference` and `0` Bloom filter false negatives.
  - 100,000-commit synthetic DAG reachability and memory budget verification.

---

## 6. Gate `G59` — `arks-vfs` Complete POSIX FUSE v7 Protocol & Dynamic OS Watchers

### 6.1 Normative requirements

1. **Complete POSIX FUSE v7 opcode dispatch & pure-Rust `/dev/fuse` loop (`crates/arks-vfs/src/{fuse_proto.rs,projection.rs}`):**
   - Implement full POSIX lifecycle opcodes over `VirtualTreeFs`: `FUSE_INIT`, `FUSE_LOOKUP`, `FUSE_FORGET`, `FUSE_GETATTR`, `FUSE_SETATTR`, `FUSE_READLINK`, `FUSE_SYMLINK`, `FUSE_MKDIR`, `FUSE_UNLINK`, `FUSE_RMDIR`, `FUSE_RENAME`, `FUSE_OPEN`, `FUSE_READ`, `FUSE_WRITE`, `FUSE_STATFS`, `FUSE_RELEASE`, `FUSE_FLUSH`, `FUSE_CREATE`, `FUSE_READDIR`.
   - Provide a pure-Rust `/dev/fuse` session loop (`serve_dev_fuse_fd`, zero `libfuse`/GPL) that fails closed cleanly when `/dev/fuse` is absent or unprivileged.
2. **Dynamic OS watcher with overflow safety (`crates/arks-vfs/src/{watcher.rs,lib.rs}`):**
   - On Linux `inotify`, dynamically register watches for newly created nested subdirectories (`IN_CREATE | IN_ISDIR`) and handle `IN_Q_OVERFLOW` by emitting a fail-safe full-rescan signal (`WatcherDrainResult { dirty_dirs, overflow_full_rescan }`) so zero edits are ever dropped under event bursts.
   - Maintain explicit per-OS capability honesty (`probe_host_vfs`) across Linux, macOS, and Windows without claiming unsupported kernel mounts.

### 6.2 Acceptance bar (`G59`)

- `crates/arks-vfs/tests/g59_vfs_posix_lifecycle_and_watcher_stress.rs` passes 100% (`cargo test -p arks-vfs --all-targets` and workspace `--features vfs`):
  - Full POSIX FUSE v7 frame lifecycle tests covering all 19 opcodes, inode refcounting/forget, rename/unlink/symlink/chmod/truncate, and error codes (`ENOENT`, `EEXIST`, `ENOTDIR`, `EISDIR`, `ENOTEMPTY`, `ENOSYS`).
  - Dynamic nested `mkdir` + high-frequency file create/modify/rename/delete watcher stress + simulated `IN_Q_OVERFLOW` full-rescan recovery (`0` dropped dirty hints).
  - Conditional live `/dev/fuse` mount test when host kernel permits (explicitly logged as `SKIP: host-gated /dev/fuse` inside unprivileged containers).

---

## 7. Gate `G60` — Long-Horizon Mixed State-Machine Model Checker & Authoritative Clean-Room Receipts

### 7.1 Normative requirements

1. **Deterministic seeded state-machine chaos oracle (`crates/arks/tests/g60_kinetic_state_machine_chaos_oracle.rs`):**
   - Executes multiple deterministic seeds × hundreds of randomized interleaved steps combining:
     - `arks` Kinetic operations (`draft`, `amend`, `absorb`, `split`, `fold`, `next`, `prev`, `sl`, `undo`, `redo`, `op restore`, `conflict list|resolve`, `ws`, `sandbox`, `swarm`, `history export|import|sync`, `kinetic disable`, `kinetic enable`),
     - stock `git` CLI operations (`commit`, `checkout`, `rebase`, `merge`, `gc --prune=now`, `notes`, `push`, `fetch`),
     - `arks serve` Smart HTTP / Kinetic API / WebDAV pushes,
     - injected crash / stale `.tmp` / re-open events.
   - Asserts **after every single step**:
     1. `git fsck --full --strict` returns `0` errors and `0` `.jjconflict-*` trees exist in ODB.
     2. Colocated `.git/HEAD`, `.git/index`, and working tree match expected state (`0` phantom inverse deletions).
     3. `K-Journal` converges cleanly, `KineticStore::verify_integrity()` passes, and committed data is never silently lost.
     4. `refs/notes/arks/meta` (including >256 fan-out trees) round-trips losslessly and `refs/arks/*` stays 100% invisible on the wire.
2. **Authoritative Docker clean-room execution (`verify/scripts/run-v200-g55-g60-kinetic-integrity.sh`):**
   - Runs `G55–G60` inside `arks-verify-m1:0.1.0` (`git version 2.39.5`) plus cgroup-isolated scale/chaos checks in `arks-stress:latest`, writing immutable receipts to `.spec/evidence/<ts>-v200-g55-g60-kinetic-integrity/{receipt.json,report.md,...}`.

### 7.2 Gate ledger (authoritative Docker clean-room receipts on `v2.0`)

| Gate | Scope | Clean-Room Status | Receipt |
|---|---|---|---|
| **G55** | Storage durability, crash-consistency & pin/epoch-safe `K-Journal` GC | **PASS** (`90/90` tests + `arks-stress` 1 GiB cgroup) | `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` |
| **G56** | `DirstateV2` racy-git elimination, full stat identity & special entries | **PASS** (`4/4` suites, 1,050-mutation oracle) | `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` |
| **G57** | `K-Merge` algebraic completeness, rename/copy detection & 10k property fuzz | **PASS** (`5/5` suites, 10k seeds + 30-case `git 2.39.5` `merge-tree` oracle) | `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` |
| **G58** | `K-DAG` & `arks-revset` differential equivalence, 0-FN Bloom & 100k scale | **PASS** (`32/32` suites, 5k revset + 1k fileset + 100k K-DAG 191ms under 1 GiB cgroup) | `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` |
| **G59** | `arks-vfs` complete POSIX FUSE v7 protocol & dynamic OS watchers | **PASS** (`13/13` suites + `--features vfs`; live `/dev/fuse` mount honestly host-gated `false` in container) | `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` |
| **G60** | Long-horizon mixed `Git <-> Kinetic <-> Notes <-> Serve` state-machine chaos + clean-room certification | **PASS** (`2/2` chaos suites + `44/44` non-regression + `0/140` OSV CVEs + `0` `G40` IP violations + `arks-stress` 1 GiB cgroup) | `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json` |

---

## 8. Release Gate Separation (Non-Negotiable)

Passing `G55–G60` certifies Kinetic engine completeness and integrity on the `v2.0` R&D branch. It does **not** automatically authorize release: promoting `v2.0` to `main`, designing parallel `v1`/`v2` prerelease channels, bumping versions, creating tags, or publishing external artifacts remain strictly **Level A2 (Owner-Only)**.
