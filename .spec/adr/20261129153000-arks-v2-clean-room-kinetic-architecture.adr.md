---
id: adr:root/20261129153000
title: Clean-room arks v2.0 Kinetic Architecture — dual-plane .git harmony, algebraic conflicts, hybrid concurrency, O(working-set) scale, and agent-native forge
status: active
created: 2026-11-29T15:30:00Z
updated: 2026-11-29T15:30:00Z
tags: [adr, v2, clean-room, kinetic, licensing, architecture, dual-plane, algebraic-conflicts, mvcc, vfs, forge, multi-agent, design]
rel:
  depends_on:
    - research:root/20261129153000
    - sot:root/product-intent
    - sot:root/crate-architecture
    - sot:root/lease-concurrency-intent
    - sot:root/arks-self-host-server
    - sot:root/arks-cli-personality-factory
    - sot:root/storage-celir-boundary
    - adr:root/20261108083507
    - adr:root/20261119200000
    - adr:root/20261119230000
---

# Clean-room `arks v2.0` Kinetic Architecture

**Status note:** Accepted as **architectural design direction** for the `v2.0` track (`design / not yet Claimed`). Does **not** alter `v1.x` GA guarantees or invent clean-room Verified status for any unimplemented `v2.0` subsystem.

## Context

`arks v1.x` achieved GA (`185/185` Git CLI commands Verified, `171/171` forge client commands Verified, `37/37` daemon Parity, `19/19` clean-room journeys faster than stock Git `2.39.5`, hardened single-binary `arks serve`, and `arks-lease` multi-session coordination). However, comparative clean-room research ([[research:root/20261129153000]]) identified six structural ceilings inherited from Git's 2005 model and `v1.x`'s focus on drop-in parity:

1. Modal staging/working-copy friction and blocking textual merge conflicts.
2. Absence of stable Change Identity across history rewrites, repo-wide atomic undo, and declarative revsets.
3. Pessimistic-only local concurrency (lacking lock-free MVCC operation-log convergence).
4. `O(repo)` physical checkout duplication across parallel agents and lack of lazy segmented commit-graph indexing.
5. Lack of stacked-diff workflows (`absorb`, `split`, `fold`, auto-restack), interactive visual DAG editing, background Commit Fabric backup, and server-side push-rebase.
6. Absence of first-class agent-native primitives (in-memory speculative sandboxes, cryptographic verification attestations, headless server Commit API).

Meanwhile, existing next-generation peers fail to solve the full problem:
- **Jujutsu (`jj`, Apache-2.0)** pioneers an elegant algebraic model and operation log, but breaks Git drop-in compatibility, leaks `.jjconflict-*` trees into colocated Git repos, omits submodules/LFS/hooks/partial-clone, relies on `gix`, and ships no server/forge.
- **Meta Sapling (`sl`, GPL-2.0 core)** pioneers `O(working set)` monorepo scaling and stacked-diff UX (Smartlog/ISL), but carries viral GPL-2.0 licensing, leaves EdenFS and Mononoke unsupported for public OSS deployment, suffers `.git` vs `.sl` split-brain, and retains modal blocking conflicts.

## Decision

`arks v2.0` adopts a **Clean-Room Dual-Plane Kinetic Architecture** governed by eight binding architectural decisions (**D1–D8**):

### D1. Strict Two-Room Clean-Room IP Boundary & Dual-License Lock
1. All `v2.0` design, crates, schemas, wire extensions, and embedded UI MUST remain dual-licensed **`Apache-2.0 OR MIT`**.
2. Implementers (human or AI agents in Room B) MUST NEVER inspect, copy, translate, or vendor code from `jj-vcs/jj` or `meta/sapling` (especially GPL-2.0 components).
3. All `v2.0` algorithms and on-disk/wire formats MUST be derived solely from Room A Specfold specifications ([[sot:root/arks-v2-nextgen-kinetic-architecture]]), standard mathematical/CS principles, public Git specs, and OS public APIs.
4. Existing zero-`gix` ([[adr:root/20261108083507]]), zero-CELIR ([[adr:root/20261119200000]]), and zero-`git`/`gh`-subprocess invariants remain absolute.

### D2. Dual-Plane Storage Architecture (`K-Store`) — Zero Split-Brain `.git` Harmony
1. **Canonical Git Plane (`.git/objects`, `.git/refs`, `.git/index`):** Remains 100% standards-faithful Git at all times (`git fsck --full --strict` MUST ALWAYS pass). Never introduce `.sl`-style incompatible repository modes and never write synthetic `.jjconflict-*` trees into Git commits.
2. **Kinetic Sidecar Plane (`.git/arks/v2/`):** Stores immutable, content-addressed Kinetic metadata (`ChangeUid`, lineage graph, algebraic conflict formulas, operation journal, segmented DAG index, verification attestations) completely ignored by stock Git.
3. **Standard Git Materialization Projection:** Conflicted Kinetic revisions project valid standard Git commits/trees (using standard conflict markers or clean projection + sidecar conflict formula) so external Git tools and IDEs never observe corrupted trees, while `arks` retains lossless algebraic semantics.
4. **Portable Identity Trailers:** When pushing to third-party Git forges (GitHub/GitLab), `arks` optionally emits standard commit trailers (`Arks-Change-Id: <crockford-base32>`) rather than non-standard commit headers; when talking to `arks serve`, full Kinetic envelopes synchronize natively via negotiated Protocol v2 capability `arks-kinetic-v1`.

### D3. Algebraic Signed-Multiset Conflict Lattice (`K-Merge`)
1. Model conflicted trees and blobs as canonical odd-length alternating signed sums over Git OIDs ($T_0 + \sum (T_{2i} - T_{2i-1})$) with exact cancellation normalization and lazy subtree recursion.
2. Every history operation (`rebase`, `merge`, `restack`, `pull`, `switch`, `absorb`) MUST succeed non-modally without halting on conflict.
3. Provide pluggable deterministic resolvers (e.g., structured lockfile/import/AST hooks) and fail-closed push fencing (`arks push` refuses unresolved conflicts to protected/public refs by default).

### D4. Hybrid Concurrency Engine (`K-Journal` + `arks-lease v2`)
1. Add an always-on, lock-free MVCC **Operation Journal** (immutable Operation DAG + View snapshots under `.git/arks/v2/journal/`) with CRDT multi-head join convergence, universal `arks undo` / `--preview` / `--at-op`, and bounded epoch compaction/GC.
2. Unify `K-Journal` with **Scoped Intent Leases (`arks-lease v2`)** so coordinated agent swarms avoid unnecessary divergence up front, while uncoordinated offline/cross-host edits still converge safely without repository corruption.
3. Canonical Git Plane writes continue to honor standard Git `*.lock` / `reftable` atomicity.

### D5. Three-Tier `O(working-set)` Virtualization & Segmented DAG (`K-Scale`)
1. **Tier 1 (Default Everywhere):** OS-native reflink/CoW cloning (`FICLONE` / `clonefile` / ReFS) + **Headless In-Memory Agent Workspaces** operating directly over `.git` objects in RAM with zero disk checkout (enabling 1,000+ isolated agent workspaces in milliseconds).
2. **Tier 2 (Optional Pure-Rust VFS — `arks-vfs` feature):** Clean-room userspace projection built exclusively on public OS interfaces (Linux FUSE3, macOS FileProvider/FUSE-T, Windows ProjFS) for `O(1)` checkout on million-file monorepos.
3. **Tier 3 (Physical Checkout + Embedded FS-Watcher):** Lightweight OS filesystem notifications + hierarchical Merkle `dirstate-v2` delivering `O(changed files)` status/snapshot without monolithic `.git/index` rewrites.
4. **Segmented Interval Commit-Graph (`K-DAG`):** Clean-room topological interval reachability index + changed-path Bloom filters extending standard Git `commit-graph` v2 for `O(1)` ancestry checks and lazy graph streaming from `arks serve`.
5. **In-Repo Versioned Sparse Profiles (`.arks/profiles/*.toml`):** Declarative shared checkout cones for teams and agents.

### D6. Adaptive Working-Copy Policy & Strict Personality Isolation (`K-Flow`)
1. `git` and `gh` personalities (`alias git=arks`, `alias gh=arks`) MUST preserve 100% `v1.x` classic staging-area, stdout, and exit-code parity (zero breaking changes).
2. Native `arks` Kinetic mode introduces **Guarded Auto-Snapshotting** (working copy as ephemeral draft `@` protected by max-file-size caps, secret-pattern quarantine, and build-system-friendly `.git/HEAD` stabilization) alongside optional selective staging, anonymous stack navigation, `absorb`, `split`, `fold`, auto-restack, multi-parent `compose` (megamerge), and composable Kinetic Revsets/Filesets.

### D7. Single-Binary Unified Forge Evolution (`K-Forge`)
1. Keep the single published binary `arks` (no separate server or GUI binaries; zero Node/Python runtime).
2. Embed a strict-CSP, zero-Node **Interactive Kinetic Graph UI** accessible both locally (`arks ui`) and remotely inside `arks serve`, supporting drag-and-drop non-blocking rebasing, stacked-diff review, interactive undo scrubbing, and live agent swarm topology.
3. Ship **Forge-Agnostic Stacked PRs** (`arks stack submit|sync`) across `arks serve` (first-class stacked PR model), GitHub, and GitLab.
4. Ship **Open-Source Commit Fabric** (automatic background ephemeral snapshot sync to `arks serve`) and **Server-Side Atomic Push-Rebase (`arks push --onto <branch>`)** — delivering Meta-class server workflows to any self-hosted or OSS team.

### D8. Agent-Native Revision Substrate (`K-Agent`)
1. Elevate `arks` beyond human-only VCS with first-class **Speculative Ephemeral Sandboxes** (`arks sandbox fork|eval|promote|discard`), **Cryptographic Verification Attestations** bound to `ChangeUid`, **Headless Server Commit API** (zero-checkout patch/merge/commit over HTTPS/JSON), and **Swarm Fan-In Convergence (`arks swarm integrate`)**.

## Consequences

- **Positive:** Resolves all six structural weaknesses of `arks v1`, absorbs and supersedes the core advantages of both `jj` and `sapling`, creates a defensible category-leading position for AI-agent + human hybrid engineering, and preserves airtight `Apache-2.0 OR MIT` dual licensing.
- **Tradeoffs & Discipline:** Adds two new inner/mid-ring crates (`arks-kinetic`, `arks-revset`) plus optional `arks-vfs`, increasing clean-room test matrix scope (`G40–G49`). Strict bottom-up phasing ([[plan:root/20261129153000]]) and mandatory non-regression on all `v1.x` clean-room gates prevent scope sprawl or stability loss.
- **Honesty:** Every capability in D2–D8 starts as **`design / not yet Claimed`** in [[sot:root/arks-v2-nextgen-kinetic-architecture]] until proven in Docker clean-room receipts.
