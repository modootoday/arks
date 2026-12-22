---
id: sot:root/arks-v2-frontier-scale-vfs-agent-forge
title: arks v2.0 Frontier Scale, Cross-Platform VFS, AI Agent Platform, Enterprise Forge and Trust R&D SoT (G61-G70)
status: active
created: 2026-12-01T08:15:00Z
updated: 2026-12-22T05:05:35Z
tags: [sot, v2, kinetic, rd, frontier, scale, monorepo, vfs, cow, protocol-v2, ssh, mcp, ast-merge, agent, tui, cli-core, forge, sqlite, ci-runner, attestation, fuzz, miri, kani, self-update, clean-room]
verify: manual
rel:
  depends_on:
    - sot:root/arks-v2-nextgen-kinetic-architecture
    - sot:root/arks-v2-kinetic-completeness-and-integrity-verification
    - sot:root/arks-repository-layout-and-history-preservation
    - sot:root/product-verification-clean-room
    - sot:root/git-compat-surface
    - sot:root/storage-celir-boundary
    - sot:root/cli-surface
    - sot:root/arks-cli-personality-factory
    - sot:root/arks-self-host-server
    - sot:root/arks-agent-product-intent
    - sot:root/clean-room-git-pin-advance
    - sot:root/public-surface
    - sot:root/external-distribution-and-registry-publishing
    - sot:root/agy-automated-development
    - sot:root/autonomous-operation
    - sot:root/structural-conventions
    - adr:root/20261129153000
    - adr:root/20261119200000
    - adr:root/20261128035000
  governs:
    - .spec/plan/20261201081500-v200-g61-g70-frontier-program.plan.md
    - .spec/sot/production-residual-register.sot.md
    - crates/arks-pack
    - crates/arks-index
    - crates/arks-store
    - crates/arks-kinetic
    - crates/arks-revset
    - crates/arks-vfs
    - crates/arks-protocol
    - crates/arks-remote
    - crates/arks-agent
    - crates/arks-server
    - crates/arks-hub
    - crates/arks
---

# `arks v2.0` Frontier Scale, Cross-Platform VFS, AI Agent Platform, Enterprise Forge & Trust R&D SoT (`G61–G70`)

Version **0.1.0** (SoT document revision — **not** a Cargo or product release tag).

**Program status (normative): ACTIVE NON-RELEASE R&D ON `v2.0` BRANCH — NOT SCHEDULED FOR RELEASE (LEVEL A2 OWNER-ONLY).**
Building upon the `21/21` Docker clean-room verified `G40–G60` baseline on `v2.0` (receipts `.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json`, `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json`, and `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json`), this Source of Truth defines the normative design, quantitative acceptance criteria, and honest host-gate boundaries for clean-room gates **`G61–G70`**, executed via [[plan:root/20261201081500]].

---

## 1. Non-Release R&D Invariants & Cross-Line Isolation

1. **Strict `v2.0` branch boundary:** All `G61–G70` R&D work lands exclusively on `v2.0` via task-scoped `agy/<lane>/<slug>` branches (`PR --base v2.0`). `main` and `v1.0` MUST NEVER be modified directly by `G61–G70` waves.
2. **Frozen Cargo version & Level A2 release lock:** Root `Cargo.toml` stays frozen at `version = "1.3.0"` across `G61–G70`. Promoting `v2.0` to `main`, bumping workspace crate versions, cutting release tags, or publishing to external registries (`crates.io`, PyPI, npm, RubyGems, Homebrew, Scoop, container registries) remains strictly **Level A2 (Owner-Only)** per [[sot:root/autonomous-operation]] and [[sot:root/external-distribution-and-registry-publishing]].
3. **Atomic shared-core isolation:** Improvements to shared `v1.x`/`v2.0` crates (`arks-pack`, `arks-index`, `arks-store`, `arks-refs`, `arks-protocol`, `arks-remote`, `arks-net`, `arks-config`, `arks-server`, `arks-hub`, `arks-agent`, `arks` Git CLI dispatch) MUST be atomically isolated in dedicated PRs labeled `port/all-active` or `port/v1.0` so the centralized `auto-port.yml` control plane can backport them cleanly without mixing Kinetic-only (`port/none`) commits. Shared code keeps the same path, module boundary and function names on both lines and changes in pairs ([[adr:root/20261222050535]]); `refactor` pull requests use `port/v1.0`, because `port/all-active` skips them on a feature-frozen line.
4. **Foundational purity invariants (non-negotiable):**
   - Single published binary `arks` with strict `git` | `gh` | `arks` personalities ([[sot:root/arks-cli-personality-factory]]).
   - Clean-room `Apache-2.0 OR MIT` (and compatible permissive) dependency graph: **zero** GPL/LGPL/AGPL dependencies (direct or transitive), **zero** `gix`, **zero** CELIR ([[adr:root/20261119200000]]), and **zero** `jj`/`sapling` source contamination (`G40` clean).
   - Zero product subprocess spawns of stock `git`, `gh`, Python, or Node.js; stock `git` is clean-room oracle only.
   - `#![forbid(unsafe_code)]` across the workspace except minimal, explicitly bounded, `// SAFETY:`-proven OS FFI modules audited under `Miri` in `G69`.
   - 100% pure filesystem `.git` compatibility (`git fsck --full --strict` clean, zero `.jjconflict-*` trees, zero `core.repositoryformatversion` / proprietary `extensions.*` coercion for Kinetic per [[sot:root/arks-repository-layout-and-history-preservation]]).
   - Evidence honesty: host runs are advisory only; host-gated OS kernel features (`dev_fuse_kernel_mount_available`, Apple Team-ID signed FSKit, Windows ProjFS driver, live third-party API secrets) MUST be reported explicitly as `false` or `SKIP: host-gated` rather than synthetic PASS.

### Primary Standards Cited

- Git on-disk formats & protocols: [`gitformat-pack(5)`](https://git-scm.com/docs/gitformat-pack), [`gitformat-index(5)`](https://git-scm.com/docs/gitformat-index) (`SDIR` sparse index), [`gitprotocol-v2(5)`](https://git-scm.com/docs/gitprotocol-v2), [`gitrepository-layout(5)`](https://git-scm.com/docs/gitrepository-layout), [`git-pack-objects(1)`](https://git-scm.com/docs/git-pack-objects) (`--name-hash-version=2`), [`git-fsmonitor--daemon(1)`](https://git-scm.com/docs/git-fsmonitor--daemon), [`git-backfill(1)`](https://git-scm.com/docs/git-backfill), [`git-worktree(1)`](https://git-scm.com/docs/git-worktree), [`git-patch-id(1)`](https://git-scm.com/docs/git-patch-id), [`gitformat-signature(5)`](https://git-scm.com/docs/gitformat-signature).
- Networking & cryptography: RFC 9113 (HTTP/2), RFC 8446 (TLS 1.3), OpenSSH `mlkem768x25519-sha256` / OpenSSH `aes256-gcm` / FIDO2 `sk-ssh-*` / OpenSSH v01 certificates / `PROTOCOL.agent`, RFC 1813 (NFSv3), Linux FUSE v7 ABI (`linux/fuse.h`).
- Agent, forge & supply-chain standards: JSON-RPC 2.0 & Model Context Protocol (MCP), `in-toto` DSSE & SLSA Provenance v1.0, OpenID Connect Core 1.0 / SAML 2.0 / W3C WebAuthn Level 2, ISO/IEC 18004 (QR Code).

---

## 2. Gate `G61` — Master Governance, Public-Surface Alignment & CI/Build Hygiene

### 2.1 Normative requirements

1. **Master specification & roadmap:** Publish [[sot:root/arks-v2-frontier-scale-vfs-agent-forge]] and [[plan:root/20261201081500]] cleanly passing all Specfold link, `governs:`, and English-only checks.
2. **Public-surface & register alignment:**
   - Align `README.md` and `docs/` with the `21/21` verified `G40–G60` receipts while honestly stating `v2.0` remains non-release R&D (`Cargo.toml` `1.3.0`).
   - Eliminate all `404` `github.com/modootoday/arks/blob/main/...` links targeting `v2.0`-only receipts (re-point to `blob/v2.0/...` or repository-relative verified pointers).
   - Reconcile [[sot:root/production-residual-register]] without erasing historical receipts: explicitly mark `M24` (CELIR) / `G22–G25` **Withdrawn** per [[adr:root/20261119200000]] in preamble and §F footer; annotate `FW-LFS` and §G `Tip currency` that the historical `9df7fb9` LFS trim was **superseded** by `v0.2.0+` native `arks lfs` and `arks serve` `/info/lfs/*`; record `G40–G60` PASS and active `G61–G70` R&D status in §H.
3. **Toolchain, container & CI hygiene:**
   - Keep `clippy.toml` `msrv = "1.85"` in Wave 0 (avoiding a 194-file mechanical `let_chains`/`is_multiple_of`/`as_chunks` diff while concurrent sibling server PRs land) and promote `clippy.toml` to `"1.88"` cleanly in Wave 6 (`G67`) alongside the SRP/lint cleanup pass.
   - Align root `Dockerfile` Rust builder image to `rust:1.88+` and OCI image URL to `https://arks.build/`.
   - Extend GitHub Actions CI workflows to exercise `--features vfs` builds/tests, `G40` clean-room IP checks (`verify/scripts/check-v2-cleanroom-license.py`), and `nightly-cleanroom.yml` coverage on `v2.0` (pinned to `ubuntu-24.04`).

### 2.2 Acceptance bar & host boundaries (`G61`)

- `python3 -I verify/scripts/public-surface-drift-check.py --strict` PASS (`0` errors, `0` warnings; `0` broken `blob/main/` links to `v2.0`-only receipts).
- `python3 -I verify/scripts/agy-governance-check.py gate --base origin/v2.0` PASS (`0` errors, `0` Hangul, `0` broken Specfold links).
- Root `Dockerfile` builder >= `rust:1.88`; CI `--features vfs`, `G40`, and `nightly-cleanroom` `v2.0` workflow checks parse and execute green (`clippy.toml` `1.88` 658-site mechanical promotion scheduled cleanly in `G67`).

---

## 3. Gate `G62` — 1M+ Monorepo Git Core Scale

### 3.1 Normative requirements

1. **Streaming `PackWriter` (`crates/arks-pack`):** Replace whole-pack in-memory accumulation with a streaming writer computing incremental SHA-1/SHA-256 pack trailers and writing compressed entries directly to disk/sink with bounded RAM (`<= 64 MiB` streaming write buffer independent of total pack byte size).
2. **Directory-aware packing (`--name-hash-version=2`):** Implement Git's `pack.nameHashVersion=2` / `--name-hash-version=2` path hashing in delta window sorting (`git-pack-objects(1)`), prioritizing same-directory and basename locality on large monorepo trees.
3. **Read-path `.bitmap` (EWAH) & `multi-pack-index` (`MIDX`) wiring (`crates/arks-pack`, `crates/arks-store`):** Wire EWAH `.bitmap` reachability lookup and `MIDX` (`objects/pack/multi-pack-index`) binary-search object lookup into `rev-list`, `upload-pack`, `repack`, and `cat-file`/object-store hot paths while maintaining strict checksum validation and fail-closed fallback to standard `.idx` v2 on absent/corrupt bitmaps or MIDX.
4. **Native `SDIR` Sparse-Index support (`crates/arks-index`):** Support reading, mutating, and writing Git's `SDIR` index extension (`gitformat-index(5)`) with cone-mode directory tree entries (`040000`), preserving 1:1 round-trip compatibility with stock `git status`, `git sparse-checkout`, and `git fsck`.
5. **Scale benchmark parity & 1M+ topology harness:** Optimize `deep_blame`, `deep_repack_1000`, and `deep_show_250` to reach **`24/24 <= 1.00x`** vs stock Git, and add a repeatable large-repo topology benchmark harness covering `100k–1M+` synthetic files and deep commit graphs under explicit cgroup memory bounds.

### 3.2 Acceptance bar & host boundaries (`G62`)

- Docker clean-room scale benchmark achieves **`24/24 <= 1.00x`** wall-clock ratio vs stock Git (`deep_blame <= 1.00x`, `deep_repack_1000 <= 1.00x`, `deep_show_250 <= 1.00x`).
- Streaming `PackWriter` peak RSS stays bounded (`<= 256 MiB` total process RSS under 1 GiB cgroup) when packing multi-hundred-MiB repositories.
- `.bitmap` + `MIDX` + `SDIR` clean-room interoperability oracle matches stock `git` output 100% and passes `git fsck --full --strict`.
- Shared-core changes in `arks-pack`, `arks-index`, and `arks-store` land in an isolated `port/all-active` PR.

---

## 4. Gate `G63` — Kinetic Binary/Mmap Storage & Sub-10ms Hot-Path Acceleration

### 4.1 Normative requirements

1. **Binary / mmap-able `K-DAG` (`crates/arks-kinetic/src/dag.rs`):** Replace JSON-only serialization with a versioned, checksum-verified binary format storing fixed-width OID arrays, parent/level tables, and variable-length Path Bloom segments suitable for read-only memory mapping (`mmap` or bounded slice views), with fail-closed checksum checks and automatic rebuild from `.git` on corruption.
2. **Binary / mmap-able `DirstateV2` wired into hot paths (`crates/arks-kinetic/src/{dirstate_v2.rs,snapshot.rs}`):** Persist `DirstateV2` in a compact binary format and wire incremental `DirstateV2` scanning directly into `snapshot_working_copy` and `arks status` while strictly preserving every `G56` invariant (full stat identity, racy-git smudge window, symlinks, gitlinks, type transitions).
3. **2-hex sidecar directory fanout (`ab/cdef...`):** Shard `$GIT_COMMON_DIR/arks/kinetic/{ops,views,meta,conflicts,attestations}/` into 2-hex prefix subdirectories (`<id[0..2]>/<id[2..]>`) with transparent legacy flat-file reader/cleanup so `100k+` sidecar objects avoid flat-directory filesystem slowdowns.
4. **Batched `K-Flow` journal & materialization (`< 10 ms` target):** Coalesce redundant index/tree reads and batch journal/envelope commits to bring steady-state `draft`/`amend`/auto-snapshot wall-clock latency below **`10 ms`** median on clean-room 10k-file repos without weakening `G55` crash durability (`sync_all` + parent dir sync + writer pins).
5. **Unlocked pack-decode & object-write in `push --onto` (`crates/arks-server`):** Execute incoming packfile decompression, delta reconstruction, and content-addressed `.git/objects` persistence **outside** `RefUpdateGate`, acquiring the ref gate strictly for atomic conflict check, rebase tree computation, and CAS ref update.

### 4.2 Acceptance bar & host boundaries (`G63`)

- Binary `K-DAG` load latency `< 5 ms` and reachability oracle matches `G58` (`0 FN` Bloom, 100k-commit DAG under 1 GiB cgroup).
- Binary `DirstateV2` passes 100% of `G56` racy-git and 1,000+ mutation differential suites with `snapshot_working_copy` / `arks status` hot-path speedup measured in clean-room.
- 2-hex fanout verified with `verify_integrity()`, `gc_journal`, and `G55` crash/fault-injection suites (`0` lost ops).
- Steady-state `K-Flow` `draft`/`amend` median `< 10 ms` in Docker clean-room (10k-file repo, 1 changed file).
- 32-agent concurrent `push --onto` stress demonstrates zero lock hold during pack decode and `0` lost commits / `0` `git fsck` errors.

---

## 5. Gate `G64` — Cross-Platform VFS, Native OS Watchers & Default-Build CoW

### 5.1 Normative requirements

1. **Promote `cow.rs` to default build:** Move Copy-on-Write / reflink primitives into default-compiled workspace code (available without `--features vfs`):
   - **Linux:** Architecture-neutral `FICLONE` ioctl (`x86_64`, `aarch64`, etc.) with transparent copy fallback on `EOPNOTSUPP`/`EXDEV`.
   - **macOS:** Directory-level APFS `clonefile(2)` (`CLONE_NOFOLLOW`) with clean fallback on non-APFS volumes.
   - **Windows:** ReFS `FSCTL_DUPLICATE_EXTENTS_TO_FILE` (`DeviceIoControl`) with clean fallback on NTFS/FAT.
2. **Linux VFS & `fanotify` (`crates/arks-vfs`):**
   - Implement `arks ws mount` / `arks ws unmount` lifecycle via `fusermount3` / `mount(2)` (pure-Rust `/dev/fuse`, zero `libfuse`/GPL).
   - Extend FUSE v7 protocol dispatch beyond the 19 `G59` opcodes to cover `FUSE_READDIRPLUS`, `FUSE_FALLOCATE`, `FUSE_FSYNC`, `FUSE_GETXATTR`/`FUSE_LISTXATTR`, `FUSE_ACCESS`, and `FUSE_LSEEK`.
   - Negotiate `FUSE_PASSTHROUGH` backing-file descriptors when kernel `FUSE_INIT` flags advertise support.
   - Add bounded LRU `read_cache` (strict configurable byte cap) and lazy ODB hydration for partial/promisor blobs.
   - Add Linux `fanotify` directory-monitoring backend alongside `inotify`, retaining overflow fail-safe full-rescan semantics.
3. **macOS VFS & `FSEvents`:**
   - Implement a **Zero-Install Loopback NFSv3 server** (pure-Rust RFC 1813 `MOUNT` v3 + `NFS` v3 over `127.0.0.1`, requiring zero kernel extensions or Apple Team-ID signing for local virtual tree mounts).
   - Provide a clean FSKit adapter boundary (`FSKit` protocol/bridge interface for signed macOS 15.4+ deployments).
   - Implement native macOS `FSEvents` directory watcher with overflow/must-scan-subdirs handling.
4. **Windows VFS & Watchers:**
   - Provide a clean Windows ProjFS (`ProjectedFSLib`) adapter boundary (`PrjStartVirtualizing` callbacks mapped onto `VirtualTreeFs`).
   - Implement native Windows `ReadDirectoryChangesW` (and NTFS USN change journal probe/adapter) watcher with buffer-overflow rescan safety.
5. **Native cross-OS `arks fsmonitor--daemon` IPC:** Implement `arks fsmonitor--daemon {start,stop,status,run}` speaking Git's `fsmonitor--daemon` IPC protocol (Unix domain socket on Linux/macOS, named pipe on Windows) backed by native OS watchers so both `arks` and stock `git` (`core.fsmonitor=true`) receive instant dirty-path tokens without Watchman.

### 5.2 Acceptance bar & host boundaries (`G64`)

- Default workspace build (without `--features vfs`) compiles and tests CoW on `ubuntu-24.04`, `macos-15`, and `windows-2025` CI runners; `--features vfs` compiles and passes all protocol, bounded-LRU, lazy-hydration, loopback NFSv3 RPC, watcher, and `fsmonitor--daemon` IPC suites in Docker clean-room and cross-OS CI.
- **Honest host-gate boundaries (mandatory reporting):**
  - Privileged Linux `/dev/fuse` mount (`arks ws mount`), `CAP_SYS_ADMIN` `fanotify` mount-mark mode, Apple Team-ID signed FSKit extension activation, and Windows ProjFS kernel driver activation remain **honestly host-gated (`false` / `SKIP: host-gated`)** inside unprivileged Docker containers and standard hosted CI runners. Receipts MUST record explicit capability flags (`dev_fuse_kernel_mount_available`, `fskit_signed_extension_available`, `projfs_driver_available`) and never report skipped kernel mounts as PASS.

---

## 6. Gate `G65` — Clean-Room Git Pin Advance, Wire Protocol v2, HTTP/2 & Post-Quantum SSH

### 6.1 Normative requirements

1. **Clean-room Git pin advance ([[sot:root/clean-room-git-pin-advance]]):** Advance `verify/Dockerfile` and `verify/images.lock.json` from stock Git `2.39.5` to `2.47+` (targeting the latest stable `2.47+`/`2.56+` release available in clean-room build), regenerate and audit the option corpus and CLI/daemon parity matrices, and prove zero unreasoned regressions against the new pin.
2. **Protocol v2 completeness (`crates/arks-protocol`, `crates/arks-remote`, `crates/arks-server`):**
   - Deltified `fetch_v2` (packfile delta reuse and thin-delta generation over Protocol v2).
   - Full client + server wiring for `filter`, `shallow`, `packfile-uris`, `ref-in-want`, `object-info`, and `server-option`.
   - SSH client Protocol v2 negotiation (`GIT_PROTOCOL=version=2` env / `SendEnv` / `ssh` request).
   - `arks-kinetic-v1` capability advertisement and negotiation over Protocol v2 (strictly opt-in; 100% invisible to stock Git peers).
3. **Modern HTTP transport & unified IPv6:**
   - HTTP/2 (`h2`) client/server transport and streaming chunked transfer encoding.
   - Migrate HTTP client paths to `ureq 3.x` (zero legacy `ureq 2.x` drift, zero CVEs).
   - Unified IPv6 `[::1]` URL parsing, listener binding, and SSRF validation across `arks-net`, `arks-remote`, `arks-server`, and `arks-hub`.
4. **Modern pure-Rust SSH stack (`crates/arks-net`, `crates/arks-remote`, `crates/arks-server`):**
   - Post-Quantum hybrid key exchange: `mlkem768x25519-sha256` (ML-KEM-768 + X25519 + SHA-256).
   - Cipher & key types: OpenSSH `aes256-gcm` AEAD cipher, FIDO2 hardware key formats (OpenSSH `sk-ssh-ed25519` and `sk-ecdsa-sha2-nistp256` verification/parsing), OpenSSH Certificate Authority v01 parsing and validation.
   - Transport reliability: automatic session rekeying (byte/time limit), bidirectional `SSH_MSG_CHANNEL_WINDOW_ADJUST` flow control (eliminating large-push/fetch stalls), `git-lfs-authenticate` command handling over SSH, and native `ssh-agent` protocol client (`SSH_AUTH_SOCK` / Windows `\\.\pipe\openssh-ssh-agent`).
5. **`arks backfill` & `extensions.compatObjectFormat` foundation:**
   - Implement `arks backfill` (`git-backfill(1)` compatible batch hydration for partial-clone missing blobs with `--min-batch-size` and `--sparse`).
   - Implement `extensions.compatObjectFormat` config recognition, loose-object mapping table scaffolding (`sha1 <-> sha256`), and fail-closed safety guards for cross-format repositories.

### 6.2 Acceptance bar & host boundaries (`G65`)

- Clean-room container pin reports `git version >= 2.47.0`; `100%` of audited CLI options, `arks daemon` flags, and stock-Git 1:1 oracle suites PASS with `0` unreasoned diffs.
- Protocol v2 interoperability suite proves stock `git >= 2.47` <-> `arks serve` and `arks` <-> stock `git-upload-pack` over HTTP/1.1, HTTP/2, IPv6 `[::1]`, and SSH across `filter`, `shallow`, `packfile-uris`, `ref-in-want`, `object-info`, `server-option`, and deltified `fetch_v2`.
- Pure-Rust SSH interoperates with stock OpenSSH (`ssh`/`sshd`) using `mlkem768x25519-sha256`, OpenSSH `aes256-gcm`, SSH CA certs, multi-MiB rekey + window-adjust transfers, `git-lfs-authenticate`, and `ssh-agent`.
- Hardware FIDO2 USB token presence tests remain host-gated (`SKIP: host-gated hardware FIDO2 token`); cryptographic signature verification and key-blob parsing of `sk-ssh-*` fixtures MUST pass 100% deterministically in clean-room.

---

## 7. Gate `G66` — AI Agent Native Platform (MCP, Semantic AST `K-Merge` & Modular `arks-agent`)

### 7.1 Normative requirements

1. **Built-in MCP server (`arks mcp serve [--stdio | --http <addr>]`):**
   - `arks`-only command (`git` personality exits non-zero).
   - Implements JSON-RPC 2.0 MCP lifecycle (`initialize`, `notifications/initialized`, `ping`), `tools/list`, `tools/call` across a 23-tool catalog (12 read-only: `arks_status`, `arks_smartlog`, `arks_revset`, `arks_diff`, `arks_conflict_list`, `arks_lease_check`, `arks_lane_list`, `arks_lane_status`, `arks_op_log`, `arks_lease_list`, `arks_sandbox_list`, `arks_policy_show`; 11 write: `arks_draft`, `arks_amend`, `arks_conflict_resolve`, `arks_sandbox_spawn`, `arks_sandbox_write`, `arks_sandbox_promote`, `arks_sandbox_discard`, `arks_lease_acquire`, `arks_lease_renew`, `arks_lease_release`, `arks_undo`), and `resources/list` / `resources/read` (`arks://repo/...`).
   - Enforces path-confinement to the active repository root, read-only vs write tool policy flags, fail-closed `.arks/policy.toml` workflow rules and `kinetic.require_lease` lease fencing on mutating MCP tools, standardized machine-readable `error_code` / `data.code` and optional `hint` fields on tool errors, localhost-only default binding for `--http`, and bearer-token auth when bound off-loopback.
2. **Syntax/AST-aware semantic `K-Merge` (`crates/arks-kinetic`):**
   - Integrate `tree-sitter` (MIT core + `Apache-2.0 OR MIT` language grammars only, verified by `G40` — e.g. Rust, TypeScript/JavaScript, Python, Go, JSON/TOML) as a pluggable `K-Merge` resolver.
   - Auto-merge disjoint AST sibling additions/reorders (e.g., independent functions, struct fields, imports) cleanly while deterministically falling back to the `G57` algebraic conflict lattice whenever AST edits overlap or syntax parsing reports error nodes.
   - Preserve 100% determinism, zero `.jjconflict-*` trees in `.git`, and clean `git fsck --full --strict`.
3. **Semantic Intent Graph & symbol-level leases:**
   - Extract symbol spans (`file#symbol_kind:name`) via `tree-sitter` and record scoped symbol leases in `$GIT_COMMON_DIR/arks/leases/intent.json`.
   - Allow two concurrent agents holding disjoint symbol leases in the same file to merge automatically via semantic `K-Merge`, while rejecting overlapping symbol claims fail-closed with structured conflict diagnostics.
4. **Modularized `arks-agent` (`crates/arks-agent`):**
   - Decompose into cohesive SRP modules: `provider`, `client`, `proxy`, `review`, and `cev` (each well below 1,000 LOC).
   - Implement real wire protocols for **Anthropic** (`/v1/messages`), **Google Gemini** (`generateContent`), **xAI** (`/v1/chat/completions`), and OpenAI-compatible endpoints, serializing/deserializing strictly via `serde_json` (zero manual JSON string interpolation).
   - Upgrade `cev-check` to scan all Unicode Hangul blocks (`U+AC00..=U+D7A3`, `U+1100..=U+11FF`, `U+3130..=U+318F`, `U+A960..=U+A97F`, `U+D7B0..=U+D7FF`).

### 7.2 Acceptance bar & host boundaries (`G66`)

- Clean-room MCP E2E suite tests both `--stdio` and `--http 127.0.0.1:<port>` transports, verifying JSON-RPC 2.0 schema compliance, tool/resource execution, and path-traversal rejection (`0` panics).
- Semantic AST `K-Merge` + symbol-lease suite passes `100%` across multi-language non-overlapping sibling merges, overlapping-symbol fail-closed collisions, malformed-syntax fallback to `G57` algebraic merge, and `G40` license audit (`0` GPL grammars).
- `arks-agent` loopback HTTP mock-server E2E passes across all 4 providers (`openai`, `anthropic`, `gemini`, `xai`) + `cev-check` full-Hangul test corpus. Live vendor API calls remain secrets-gated (`SKIP: secrets-absent`).

---

## 8. Gate `G67` — Multi-Workspace Colocation, Interactive TUI & CLI Core Phase 2

### 8.1 Normative requirements

1. **Multi-workspace Git worktree colocation (`arks ws spawn --colocate`):**
   - Spawn Kinetic workspaces backed by genuine stock-Git linked worktrees (`$GIT_COMMON_DIR/worktrees/<name>` + `<ws>/.git` gitdir pointer) so both `arks ws list` and `git worktree list` observe identical live workspaces with `git fsck --full --strict` clean and zero phantom inverse deletions.
2. **`Arks-Change-Id` & `git-patch-id` classic Git + `stack sync` wiring:**
   - Emit/preserve optional `Arks-Change-Id` trailers (opt-in / hook-safe per [[sot:root/arks-repository-layout-and-history-preservation]]) and compute standard `git-patch-id` fingerprints so `arks stack sync` accurately tracks rewritten commits across stock `git rebase` and `git commit --amend`.
3. **Interactive terminal TUI (`Apache-2.0 OR MIT` pure-Rust):**
   - Implement `arks split -i`, `arks fold -i`, and visual Smartlog `arks undo -i` using a clean-room permissive TUI stack (zero GPL).
   - Fail closed cleanly with actionable hint when stdin/stdout is non-TTY unless driven by deterministic scripted-key test input (`ARKS_TUI_SCRIPT` / pseudo-terminal harness for clean-room testing).
4. **CLI Core Phase 2 (`crates/arks`, `crates/arks-hub`):**
   - Replace ad-hoc argument parsing with a declarative `FlagSpec` + recursive `Subcommand` registry eliminating silent flag drops (unrecognized flags always fail closed with personality-accurate exit codes).
   - Standardize `--json` error envelopes (`{"ok":false,"error":{"code":...,"message":...,"hint":...}}`) across JSON-capable commands. When the envelope is emitted it is written exactly once, on stdout; the plain-text `error: ...` diagnostic MUST NOT be repeated on stderr for the same failure, so callers that capture stdout and stderr together still parse a single JSON document (#898).
   - Unify `git_dispatch` and `arks-hub` command registration into a single metadata registry powering help, dispatch, and multi-level shell completions (`bash`, `zsh`, `fish`, `powershell`).
   - Purge all remaining user-facing `"Partial"` wording from CLI help, error text, and public docs (every command is either Verified or explicitly fails closed as unsupported per rule `29-stub-vs-claimed`).
   - Decompose all remaining `2,000+` LOC Rust source files in product crates into cohesive SRP submodules (`<= 1,000` LOC per file target per [[sot:root/structural-conventions]]).

### 8.2 Acceptance bar & host boundaries (`G67`)

- `arks ws spawn --colocate` passes stock `git worktree list`, concurrent cross-workspace commits, and `git fsck --full --strict` in Docker clean-room.
- `Arks-Change-Id` + `patch-id` survival oracle passes across `git rebase`, `git commit --amend`, and `arks stack sync`.
- `arks split -i`, `arks fold -i`, and `arks undo -i` pass scripted/PTY E2E suites + non-TTY fail-closed tests.
- Flag-drop regression suite proves `0` silent drops across registered commands; user-facing `"Partial"` string audit returns `0` hits; workspace LOC audit confirms `0` production `.rs` files exceeding `2,000` LOC (excluding generated data tables if any, explicitly documented).

---

## 9. Gate `G68` — Enterprise Self-Hosted Forge (`arks serve`) & Live GitHub/GitLab `stack`

### 9.1 Normative requirements

1. **Unified Embedded SQLite (`WAL`) Storage & Encrypted Secrets (`crates/arks-server`, `crates/arks-hub`):**
   - Unify `ForgeStore` and `HubStore` onto embedded SQLite in `WAL` mode (bundled permissive/Public-Domain SQLite, zero external DB service requirement) with automatic, idempotent, lossless migration from legacy JSON `store.json` (retaining backup snapshot).
   - Store `action_secrets` with authenticated envelope encryption (per-secret DEK wrapped by operator KEK via AEAD; plaintext never written to SQLite or logs).
2. **Streaming Git LFS & S3 Presigned URLs:**
   - Stream LFS `PUT`/`GET` payloads directly between HTTP body and disk with bounded RAM (`<= 16 MiB` buffer per request, supporting multi-GiB objects without OOM).
   - Add optional S3-compatible presigned URL backend (pure-Rust AWS SigV4) returning direct `upload`/`download` actions in LFS Batch API responses when configured.
3. **Trigram Inverted Code Search Index:**
   - Maintain an incremental trigram inverted index per repository inside SQLite/sidecar index for fast literal/regex code search in `arks serve` Web UI and REST API.
4. **Sandboxed CI/Actions Runner & Speculative Merge Queue:**
   - Execute workflow jobs inside Linux namespaces/cgroups/seccomp (or OCI runtime when available), reporting explicit capability status and failing closed when strict sandbox isolation is requested on an unprivileged host.
   - Support `needs:` job dependency DAGs, `strategy.matrix` expansion, job `artifacts` and `cache` endpoints, distributed pull-runner registration/claim/heartbeat API, and per-job OIDC JWT minting (`/.well-known/openid-configuration` + JWKS).
   - Implement an automated speculative Merge Queue validating stacked/queued PRs against rolling base trees + required CI checks before atomic fast-forward/merge.
5. **Real GitHub & GitLab `arks stack` / `arks sl --live` Clients:**
   - Implement real GitHub (`api.github.com` GraphQL + REST pagination + `429`/retry-after backoff) and GitLab (`api/v4` Merge Requests + stack metadata notes) drivers for `arks stack` and `arks sl --live`.
6. **Enterprise Identity & Rich Zero-Node Web UI:**
   - OIDC SSO login, SAML 2.0 SP ACS verification, WebAuthn Passkeys (`FIDO2` ceremony), and hierarchical Organization/Team RBAC.
   - Server-Sent Events (SSE) live log/event streaming, `1,000+`-commit HTML5 Canvas `/graph` renderer, 3-way interactive browser conflict resolver wired to `K-Merge`, and pure-Rust ISO/IEC 18004 QR code SVG renderer for TOTP 2FA enrollment (zero Node.js, zero external CDN, CSP-strict).

### 9.2 Acceptance bar & host boundaries (`G68`)

- Legacy JSON -> SQLite WAL lossless migration + 64-thread concurrent write stress passes with `0` `SQLITE_BUSY` failures, `0` lost updates, and encrypted-at-rest `action_secrets` verification.
- Streaming LFS passes 256 MiB+ transfer under 1 GiB cgroup with bounded RSS; S3 presigned URL flow passes against loopback S3 mock server.
- Trigram search returns exact matches in `< 100 ms` on a 10k-file benchmark repo.
- Actions DAG (`needs:` + `matrix` + artifacts/cache + pull runner + OIDC JWT) and speculative Merge Queue pass clean-room E2E.
- GitHub GraphQL/429 and GitLab `api/v4` `arks stack` / `arks sl --live` pass loopback mock-forge E2E (live internet GitHub/GitLab API tests remain secrets-gated `SKIP: secrets-absent`).
- OIDC, SAML 2.0, WebAuthn Passkeys, Org/Team RBAC, SSE, 1k-commit Canvas `/graph`, 3-way conflict UI, and ISO 18004 QR SVG pass headless/HTTP DAST + CSP-strict verification.
- **Host-gate boundary:** Privileged Linux `CLONE_NEWUSER`/`CLONE_NEWNET`/cgroupv2/seccomp runner sandboxing is explicitly probed (`ci_sandbox_namespace_available`) and reported honestly inside unprivileged containers; strict isolation mode fails closed when kernel namespaces are unavailable.

---

## 10. Gate `G69` — Cryptographic Trust, Secret Scanning & Formal/Fuzz Verification

### 10.1 Normative requirements

1. **Signed `VerificationAttestation` & Forge Ruleset Enforcement:**
   - Encode Kinetic `VerificationAttestation` payloads as `in-toto` DSSE envelopes (`application/vnd.in-toto+json`) carrying SLSA Provenance v1.0 predicates, signed with Ed25519 (and Sigstore bundle-compatible verification format).
   - Wire `arks serve` branch/merge rulesets (`require_signed_attestation`) to verify DSSE signatures and predicate digests fail-closed prior to push/merge acceptance.
   - Cryptographically sign `audit.jsonl` entries (Ed25519 chained signatures over prior entry hash + record) with `arks serve audit-verify` proving tamper detection.
2. **Built-In Streaming Secret Scanning & Push Protection:**
   - Scan incoming `receive-pack` blobs and local `draft`/`commit` staged blobs in a streaming pass (bounded memory) using high-precision token signatures + entropy heuristics, blocking secret leaks fail-closed with actionable remediation and audited allowlist/bypass controls.
3. **Continuous Fuzzing (`fuzz/` workspace — 8 targets):**
   - Create an isolated `fuzz/` workspace containing **8** `cargo-fuzz` / `libFuzzer` targets: (1) `pack_delta_decode`, (2) `index_sdir_parse`, (3) `protocol_v2_pktline`, (4) `ssh_packet_kex`, (5) `revset_fileset_parse`, (6) `kdag_dirstate_bin`, (7) `fuse_v7_frame`, and (8) `git_object_parse`.
   - Seed corpora and run bounded smoke fuzzing in CI (`0` panics, `0` OOM aborts).
4. **Memory-Safety (`Miri`) & Formal Verification (`Kani`):**
   - Run `Miri` in CI across all `unsafe` wrappers in `arks-vfs` and `os_store` / low-level platform helpers (`0` Undefined Behavior findings).
   - Author and run `Kani` formal bounded model-checking proofs covering: (a) `K-Merge` algebraic conflict lattice laws, (b) `K-Journal` pin/epoch monotonicity invariants, and (c) `arks-pack` delta copy/insert slice bounds (`0` verification failures).
5. **Automated Supply-Chain Policy (`deny.toml`):**
   - Commit root `deny.toml` enforcing permissive license allowlist (`Apache-2.0`, `MIT`, `BSD-*`, `ISC`, `Unicode-3.0`, `Zlib`, `CC0-1.0`, `MPL-2.0` if explicitly justified — **zero GPL/LGPL/AGPL**, explicit ban on `gix*` and `celir*`), duplicate/advisory policies, and wire `cargo-deny` + `cargo-audit` into CI.

### 10.2 Acceptance bar & host boundaries (`G69`)

- DSSE/SLSA attestation sign/verify + tamper rejection + forge ruleset enforcement + signed `audit.jsonl` tamper detection pass `100%` in Docker clean-room.
- Secret scanning catches `100%` of synthetic token fixture suite with `0` false-positive crashes and bounded streaming RSS.
- All **8/8** `fuzz/` targets build and pass smoke corpus runs (`0` crashes/panics).
- `Miri` reports `0` UB across targeted `unsafe` unit harnesses; `Kani` reports `100%` SUCCESS across all 3 proof harnesses.
- `cargo deny check` and `cargo audit` report `0` errors and `0` unpatched CVEs.

---

## 11. Gate `G70` — Self-Updater, Packaging Readiness, Cross-OS Oracles & Integrated `G61–G70` Certification

### 11.1 Normative requirements

1. **Cryptographically Verified Self-Updater (`arks update`):**
   - `arks`-only subcommand (`git` personality MUST exit `1` to preserve drop-in `git` parity).
   - Queries configurable release manifest endpoint, verifies `SHA256SUMS` + signed provenance/attestation before staging, automatically falls back from glibc to static musl Linux artifacts when host glibc is older than artifact requirement, performs atomic binary replacement, executes post-swap `arks --version` health probe, and rolls back automatically on failure.
   - Verified end-to-end against a loopback HTTPS/HTTP mock release server (including tamper rejection, glibc-to-musl fallback, and forced-failure rollback).
2. **Global Packaging & Distribution Readiness (Zero External Publish):**
   - Verify `manylinux_2_28` glibc symbol portability for Linux binaries/wheels.
   - Expand `npm` packaging templates to **8** platform targets (`linux-x64-gnu`, `linux-x64-musl`, `linux-arm64-gnu`, `linux-arm64-musl`, `darwin-x64`, `darwin-arm64`, `win32-x64`, `win32-arm64`).
   - Add Windows ARM64 (`arm64-mingw-ucrt`) RubyGems platform packaging support.
   - Add/validate `.deb`, `.rpm`, Helm chart (`deploy/helm/arks/`), distroless container image, `winget` manifest templates, and Homebrew tap / Scoop bucket auto-sync workflow templates (dry-run validated only; live publish stays Level A2).
   - Verify the **21-crate** workspace publish dependency graph via `cargo package --list` / dry-run check without bumping `1.3.0` or publishing.
3. **Cross-OS Native Stock-Git Oracle Suites:**
   - **macOS APFS oracle (`macos-15` CI):** case-insensitive/Unicode normalization paths, APFS `clonefile`, symlinks, `FSEvents`, `fsmonitor--daemon`, and stock `git` 1:1 round-trip.
   - **Windows NTFS/ReFS oracle (`windows-2025` CI):** CRLF/autocrlf, reserved filenames, long paths, symlinks/junctions, `ReadDirectoryChangesW`, ReFS CoW fallback, `fsmonitor--daemon` named pipes, and stock `git` 1:1 round-trip.
4. **Integrated `G61–G70` Docker Clean-Room Certification:**
   - Provide `verify/scripts/run-v200-g61-g70-frontier.sh` running the integrated `G61–G70` verification matrix plus `v1.x` and `G40–G60` non-regression checks inside Docker clean-room (`arks-verify-m1` updated pin + `arks-stress` cgroup envelope), emitting immutable receipts under `.spec/evidence/<ts>-v200-g61-g70-frontier/{receipt.json,report.md,...}`.

### 11.2 Acceptance bar & host boundaries (`G70`)

- `arks update` loopback E2E passes happy path, tampered-checksum rejection, glibc-to-musl fallback, atomic rollback, and `git update` exit-1 personality guard.
- All packaging dry-runs (`manylinux_2_28` symbol audit, 8-target npm metadata, RubyGems win-arm64 spec, `.deb`/`.rpm`/Helm/distroless/`winget`/tap-sync lint, 21-crate graph audit) pass `100%` without modifying `Cargo.toml` `1.3.0` or pushing external artifacts.
- `macos-15` APFS and `windows-2025` NTFS/ReFS oracle CI suites pass `100%`.
- Integrated `G61–G70` Docker clean-room receipt records **`31/31` (`G40–G70`) PASS**, `0` `v1.x` regressions, `0` `G40` IP violations, and `0` OSV CVEs, with all host-gated items explicitly flagged.

---

## 12. Gate Ledger (`G61–G70` on `v2.0`)

Authoritative integrated Docker clean-room certification receipt (`arks-verify-m1:0.1.0`, Debian Trixie `git 2.47.3`, `OpenSSH 10.0p2`, `rustc 1.99.1`, `1,043` clean-room tests PASS, `0` failed, `0` `v1.x` regressions, `0` `G40` IP violations, `0/151` live OSV CVEs, `7/7` `G70` packaging dry-runs PASS with `--binary /target/debug/arks` ELF audit, `Cargo.toml` frozen at `1.3.0`, `release_scheduled: false`): `.spec/evidence/20261203125614-v200-g61-g70-frontier/receipt.json` + `.spec/evidence/20261203125614-v200-g61-g70-frontier/report.md` (superseding prior baseline `.spec/evidence/20261203083748-v200-g61-g70-frontier/receipt.json`).

| Gate | Scope | Target Wave | Clean-Room Status | Host-Gate Boundaries |
|---|---|---|---|---|
| **G61** | Master SoT/plan, public-surface & register reconciliation, MSRV/Dockerfile/CI hygiene (`604` prod `.rs` `<2k` LOC, `0` Hangul, `0` unwrap/stub) | Wave 0 | **PASS** (clean-room) | None |
| **G62** | 1M+ monorepo Git core scale (streaming `PackWriter`, `--name-hash-version=2`, `.bitmap`/`MIDX`, `SDIR`, SHA-256; `105` tests PASS) | Wave 1 | **PASS** (clean-room) | None (Docker verified) |
| **G63** | Binary/mmap `K-DAG` & `DirstateV2`, 2-hex sidecar fanout, `<10ms` `K-Flow`, unlocked `push --onto` & `G55–G58` (`180` tests PASS) | Wave 2 | **PASS** (clean-room) | None (Docker verified) |
| **G64** | Default-build CoW (`FICLONE`/`clonefile`/ReFS), Linux/macOS/Windows VFS, OS watchers, `fsmonitor--daemon` IPC & `G59` (`55` tests PASS) | Wave 3 | **PASS** (clean-room) | Live `/dev/fuse` (`false` in container), `CAP_SYS_ADMIN` `fanotify`, Apple Team-ID FSKit, Windows ProjFS kernel driver |
| **G65** | Git pin advance (`2.47.3`), Protocol v2 full + `arks-kinetic-v1`, HTTP/2 + `ureq 3.x` + IPv6, PQ SSH (`OpenSSH 10.0p2`), `backfill`, `compatObjectFormat` (`34` tests PASS + `receipt_g65.json`) | Wave 4 | **PASS** (clean-room) | Physical USB FIDO2 token presence (`sk-ssh-*` fixtures verified in clean-room) |
| **G66** | Built-in MCP server, `tree-sitter` AST `K-Merge`, Semantic Intent Graph/symbol leases, modular `arks-agent` (4 providers + full Hangul `cev-check`), WASM pure core (`64` tests PASS) | Wave 5 | **PASS** (clean-room) | Live vendor LLM API keys (4-provider loopback mock E2E verified) |
| **G67** | `ws spawn --colocate`, `Arks-Change-Id`/`patch-id` + `stack sync`, interactive TUI, CLI Core Phase 2, purge `"Partial"`, SRP `<2k` LOC (`27` tests PASS) | Wave 6 | **PASS** (clean-room) | None (scripted/PTY E2E in Docker) |
| **G68** | SQLite WAL unified forge + encrypted secrets, streaming LFS + S3, trigram search, sandboxed Actions, Merge Queue, GitHub/GitLab `stack`, OIDC/SAML/Passkeys/Org-Team RBAC/SSE/Canvas `/graph`/3-way conflict UI/ISO 18004 QR (`161` tests PASS) | Wave 7 | **PASS** (clean-room) | Live internet GitHub/GitLab APIs (secrets-gated `false`); privileged Linux namespaces in unprivileged containers |
| **G69** | `in-toto` DSSE/SLSA attestations + rulesets, signed `audit.jsonl`, streaming secret scanning, 8 `fuzz/` targets (`2,088` inputs), `Miri` + `Kani` CI + deterministic mirrors, `deny.toml` (`368` tests PASS) | Wave 8 | **PASS** (clean-room + CI) | `Miri`/`Kani` execute in `.github/workflows/g69-formal-and-supply-chain.yml`; deterministic mirrors verified in Docker |
| **G70** | `arks update` self-updater (`6` E2E PASS), global packaging readiness (`7/7` dry-run checks PASS incl. `--binary` ELF audit: 21-crate, 8-target npm/RubyGems, `manylinux_2_28`, `.deb`/`.rpm`/Helm/Distroless/WinGet/tap-sync LF), macOS/Windows oracles (`4` portable + native `macos-15`/`windows-2025` CI), integrated `G61–G70` receipt (`31/31` `G40–G70` PASS) | Wave 9 | **PASS** (clean-room + 3-OS CI) | Native APFS & NTFS/ReFS execute on `macos-15` & `windows-2025` CI; external registry publish & tagging remain Level A2 owner-only |

---

## 13. Release Gate Separation (Non-Negotiable)

Passing `G61–G70` certifies frontier scale, cross-platform VFS, AI agent platform, enterprise forge, cryptographic trust, and packaging readiness on the `v2.0` R&D branch. It does **not** authorize release: merging `v2.0` into `main`, updating `v1.0`, bumping `Cargo.toml` past `1.3.0`, tagging any release, or publishing to external registries remain strictly **Level A2 (Owner-Only)**.
