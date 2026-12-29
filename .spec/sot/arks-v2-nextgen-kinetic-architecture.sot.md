---
id: sot:root/arks-v2-nextgen-kinetic-architecture
title: arks v2.0 Next-Generation Kinetic Architecture (Design SoT)
status: active
created: 2026-11-29T15:30:00Z
updated: 2026-12-21T17:17:58Z
tags: [sot, v2, kinetic, verified, clean-room, dual-plane, algebraic-conflicts, mvcc, journal, revset, vfs, stacked-pr, commit-fabric, multi-agent, zero-coercion, interop]
verify: manual
rel:
  depends_on:
    - sot:root/rest-api-standards
    - sot:root/serve-operations
    - sot:root/identity-and-access
    - research:root/20261129153000
    - adr:root/20261129153000
    - sot:root/product-intent
    - sot:root/product-naming
    - sot:root/crate-architecture
    - sot:root/git-compat-surface
    - sot:root/cli-surface
    - sot:root/arks-cli-personality-factory
    - sot:root/arks-repository-layout-and-history-preservation
    - sot:root/arks-v2-kinetic-completeness-and-integrity-verification
    - sot:root/lease-concurrency-intent
    - sot:root/arks-lease
    - sot:root/arks-self-host-server
    - sot:root/arks-hub-product-intent
    - sot:root/arks-agent-product-intent
    - sot:root/storage-celir-boundary
    - sot:root/product-verification-clean-room
    - adr:root/20261108083507
    - adr:root/20261119200000
  governs:
    - .spec/research/20261129153000-arks-jj-sapling-comparative-clean-room.research.md
    - .spec/adr/20261129153000-arks-v2-clean-room-kinetic-architecture.adr.md
    - .spec/plan/20261129153000-arks-v2-nextgen-roadmap.plan.md
    - .spec/plan/20261129160000-arks-v2-zero-convergence-implementation.plan.md
---

# `arks v2.0` Next-Generation Kinetic Architecture

Version **0.6.2** (SoT document revision — **not** a Cargo or product release tag).

**Honesty class: VERIFIED ON `v2.0` R&D BRANCH (`21/21` CLEAN-ROOM GATES `G40–G60` PASS); `main` FROZEN ON `v1.x` GA (NON-RELEASE R&D PENDING LEVEL A2 OWNER DECISION).** All 7 Kinetic pillars (`K-Store`, `K-Merge`, `K-Journal + Lease v2`, `K-Scale`, `K-Flow`, `K-Forge`, `K-Agent`), Zero-Coercion cross-mode interop (`G40–G54`), and exhaustive engine completeness & adversarial integrity verification (`G55–G60`, governed by [[sot:root/arks-v2-kinetic-completeness-and-integrity-verification]]) are verified in Docker clean-room (`arks-verify-m1:0.1.0` `git version 2.39.5` + cgroup-isolated `arks-stress:latest` `--memory=1g --cpus=2`; latest receipt `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json`). Per owner directive, `v2.0` remains an ongoing R&D line (`Cargo.toml` frozen at `1.3.0`) and MUST NOT be promoted to `main`, tagged, or published until explicit Level A2 owner approval. Container runners lack `/dev/fuse` kernel mount capability (`dev_fuse_kernel_mount_available: false`); all 19 POSIX FUSE v7 opcodes, `VirtualTreeFs`, dynamic OS watchers, and `--features vfs` compilation are verified in clean-room while live kernel FUSE mounts remain host-privileged (`OD-3`).

Grounded in [[research:root/20261129153000]] and [[adr:root/20261129153000]]. Preserves all `v1.x` invariants: single binary `arks`, `Apache-2.0 OR MIT`, zero `git`/`gh` product spawns, zero `gix`, zero CELIR, and 100% pure `.git` interoperability.

---

## 1. Architectural overview: the 7 Kinetic pillars

```text
+---------------------------------------------------------------------------------+
|                         Single Published Binary: arks                           |
|  [git personality: 100% v1 drop-in] | [gh personality] | [arks Kinetic & UI]    |
+---------------------------------------------------------------------------------+
|  Pillar 5: K-Flow (Guarded Auto-Snapshot, absorb/split/fold/compose, Revsets)   |
|  Pillar 6: K-Forge (Smartlog, Zero-Node arks ui, Stacked PRs, Commit Fabric,    |
|                     Server-Side Atomic Push-Rebase via arks serve)              |
|  Pillar 7: K-Agent (Speculative Sandboxes, Attestations, Headless Commit API)   |
+---------------------------------------------------------------------------------+
|  Pillar 2: K-Merge          | Pillar 3: K-Journal + Lease | Pillar 4: K-Scale   |
|  Algebraic Conflict Lattice | Lock-Free MVCC Op-DAG +     | In-Mem / CoW / VFS  |
|  + Pluggable Resolvers      | Scoped Intent Leases v2     | + K-DAG Segmented   |
+---------------------------------------------------------------------------------+
|  Pillar 1: K-Store — Dual-Plane Repository Substrate                            |
|  [Canonical Git Plane: .git/objects, refs, index (100% git fsck pure)]          |
|  [Kinetic Sidecar Plane: .git/arks/kinetic/ (semantic, version-free metadata)]  |
+---------------------------------------------------------------------------------+
```

---

## 2. Clean-room IP, branch isolation & dependency invariants (normative)

1. **License lock:** Every crate, module, embedded web asset, and test fixture added for `v2.0` MUST be licensed `Apache-2.0 OR MIT`. No GPL, LGPL, or AGPL dependencies (direct or transitive) are permitted.
2. **Zero external VCS code contamination:** Implementers MUST NOT read, copy, port, or translate source code from `jj-vcs/jj` or `meta/sapling`.
3. **Engine purity:** All `v2.0` engines MUST run in-process in pure Rust atop `arks-hash` / `arks-oid` / `arks-object` / `arks-store` / `arks-refs` / `arks-index`. Zero `gix`, zero CELIR, zero `git`/`gh`/Python/Node runtime spawns.
4. **Zero `v1.x` regression:** Existing `git`, `gh`, `daemon`, and `serve` clean-room gates (`185/185` CLI, `1,852` options, `171/171` hub, `37/37` daemon, `19/19` journeys, `27` serve E2E suites) MUST remain green without behavioral regression.
5. **Dedicated `v2.0` branch isolation (owner directive):** Because `v2.0` introduces large-scale architectural expansion, `main` MUST remain strictly isolated on `v1.x` GA. All `v2.0` work MUST land on the dedicated long-lived integration branch **`v2.0`** via wave-scoped topic branches (`agy/<lane>/v200-<slug>` → PR `--base v2.0`). Promoting `v2.0` into `main` or tagging `v2.0.0` is strictly **Level A2 (Owner-Only)** after `G49` passes with zero remaining defects.

---

## 3. Pillar 1 — `K-Store`: Dual-Plane Storage & Zero-Split-Brain `.git` Harmony

### 3.1 On-disk layout

`K-Store` MUST NOT alter standard `.git` layout semantics. All Kinetic data resides strictly under `$GIT_COMMON_DIR/arks/kinetic/` (content-addressed, atomic rename on write, ignored by stock Git, governed by [[sot:root/arks-repository-layout-and-history-preservation]]):

```text
.git/
  objects/                     # Canonical Git Plane (100% pure SHA-1 or SHA-256 Git ODB)
  refs/                        # Canonical Git Plane (files or reftable; stock-Git pure)
  index                        # Canonical Git Plane (always valid Git index)
  arks/
    leases/                    # Unified durable.json + intent.json + server/ leases
    kinetic/
      format                   # Semantic marker: "arks-kinetic\nschema=2\nstate=enabled|disabled\n"
      meta/                    # Content-addressed Commit Envelope records (by Commit OID)
      conflicts/               # Content-addressed Algebraic Conflict Tree manifests
      journal/
        ops/                   # Immutable Operation objects (content-addressed by hash)
        views/                 # Immutable RepoView snapshots (content-addressed by hash)
        heads/                 # Lock-free multi-head pointer files (one file per active op-head)
      dag/                     # K-DAG segmented topological interval index + Bloom filters
      workspaces/              # Per-workspace state, dirstate-v2 Merkle cache, sparse profile binding
      attestations/            # Content-addressed verification receipts bound to ChangeUid
```

### 3.2 Kinetic Commit Envelope (`meta`)

Every commit created or rewritten in Kinetic mode produces a standard Git commit in `.git/objects/` plus an immutable `KineticEnvelope` record in `.git/arks/kinetic/meta/` (and optionally mirrors portable metadata to standard `refs/notes/arks/meta` per [[sot:root/arks-repository-layout-and-history-preservation]]):

| Field | Type | Semantics |
|-------|------|-----------|
| `commit_oid` | `Oid` (SHA-1 or SHA-256) | Exact Git Commit OID in the Canonical Git Plane |
| `change_uid` | `[u8; 16]` (128-bit) | Stable logical work identity preserved across `amend`, `rebase`, `split`, `absorb`, and `restack`; displayed in Crockford Base32 (`k-` prefix or shortest unique prefix) |
| `predecessors` | `Vec<MutationEdge>` | `(old_commit_oid, cause, timestamp, actor)` forming an immutable evolution DAG |
| `conflict_ref` | `Option<Oid>` | Pointer to an Algebraic Conflict Manifest in `conflicts/` if this revision carries unresolved conflicts |
| `provenance` | `Option<ProvenanceHeader>` | Optional structured metadata: `actor_kind` (`human|agent|ci`), `session_id`, `task_ref`, `intent_summary`, `attestation_oids` |
| `visibility` | `Draft | Public | Archived` | Governs immutability guardrails and Smartlog default display |

Commits created externally by stock `git` (with no `meta/` record) MUST be synthesized deterministically on read: `change_uid` derived from `refs/notes/arks/meta` or `Arks-Change-Id` commit trailer if present, else deterministic keyed digest `H("arks-synth-change-v2" || commit_oid)`.

### 3.3 Clean Git projection invariant (solving `.jjconflict-*` pollution)

1. When a Kinetic revision contains unresolved conflicts (`conflict_ref = Some(cid)`), the Canonical Git Plane commit MUST remain a **valid, standard Git tree** passing `git fsck --full --strict`.
2. `K-Store` MUST NEVER inject synthetic `.jjconflict-*` subdirectories into Git trees.
3. Instead, the Canonical Git Plane tree stores standard materialized diff3/conflict-marked blobs (for conflicted files) while the exact lossless algebraic conflict expression lives in `.git/arks/kinetic/conflicts/<cid>`, and GC reachability of conflict-input Git trees is preserved via commit-backed hidden internal keep-refs (`refs/arks/keep/<oid>`).
4. Stock `git` commands (`git status`, `git diff`, `git log`, IDE plugins) see ordinary readable conflict files, while `arks` operations read the exact algebraic tree from `conflicts/<cid>`.

### 3.4 External `git` reconciliation

On every `arks` invocation in a Kinetic-enabled repo, `K-Store` compares the current Canonical Git Plane (`HEAD`, `refs/heads/*`, `refs/tags/*`, `refs/remotes/*`) against the latest `RepoView` in `K-Journal`. If external `git` mutations occurred, `K-Journal` appends a deterministic `ExternalGitImport` operation recording exact ref deltas — never silently dropping index or ref state.

---

## 4. Pillar 2 — `K-Merge`: Algebraic Conflict Lattice & Non-Modal Execution

### 4.1 Mathematical model

For any repository path (tree or blob), define a **Conflict State** as an ordered odd-length sequence of optional Git OIDs (where `None` denotes absence/deletion):

$$S = (p_0, b_1, p_1, b_2, p_2, \dots, b_k, p_k) \quad \equiv \quad p_0 + \sum_{i=1}^{k} (p_i - b_i)$$

- A clean (non-conflicted) state has $k = 0$: $S = (p_0)$.
- A standard 3-way merge of `ours` ($A$) and `theirs` ($C$) from common base ($B$) is represented algebraically as $(A, B, C) \equiv A + (C - B)$.
- Applying a change $(X - Y)$ to an already-conflicted state $S$ simply concatenates the terms: $S + (X - Y)$.

### 4.2 Canonical simplification & lazy recursion (normative)

`K-Merge` MUST implement deterministic normalization:

1. **Exact cancellation:** If any positive term $p_i$ equals any negative term $b_j$ (identical OID and file mode), remove the canceling pair $(p_i, b_j)$.
   - *Guarantee:* Rebasing conflicted revision $C + (B - A)$ onto $D$ computes $D + ((C + (B - A)) - C) = D + (B - A)$, eliminating recursive nested conflicts.
   - *Guarantee:* Reverting a conflicted revision $E$ atop $C$ computes $E + (C - E) = C$, cleanly restoring $C$.
2. **Idempotent same-change rule (configurable):** When `kinetic.merge.same-change = accept` (default), if all remaining positive terms equal a single value $V$ after cancellation, collapse to clean state $(V)$. Under `strict`, preserve exact multiset algebra.
3. **Subtree laziness:** Tree-level resolution MUST check tree OIDs before descending. Subtrees where all terms simplify to a single OID MUST NOT be traversed (`O(modified paths)` complexity).
4. **Blob-level hunk lattice:** For conflicted text blobs, run `arks`'s zero-alloc `xdiff` across each $(p_i - b_i)$ diff relative to $p_0$, resolving disjoint hunks automatically and emitting minimal algebraic hunk conflicts only where line spans genuinely overlap.

### 4.3 Non-modal execution, semantic resolvers, and push safety fence

1. **Zero modal halts:** `arks rebase`, `arks merge`, `arks restack`, `arks pull`, `arks switch`, and `arks absorb` in Kinetic mode MUST ALWAYS complete and write valid `K-Store` revisions even when conflicts exist.
2. **Resolution propagation:** Resolving a conflict in revision $R$ computes the resolution delta and automatically rebases all mutable descendants of $R$ via algebraic simplification, propagating the resolution downstream.
3. **Pluggable deterministic resolvers (`MAY`):** Repositories may declare deterministic resolvers in `.arks/resolvers.toml` (e.g., sorted JSON/TOML/lockfile/import mergers) executed cleanly inside `K-Merge` before marking a hunk conflicted.
4. **Structured conflict handoff:** `arks conflict list --json` and `arks conflict inspect <rev> --json` emit machine-readable conflict descriptors (file path, sides, base, hunks, owning `ChangeUid`) so specialized agents or humans can resolve delegated conflicts asynchronously.
5. **Fail-closed push fence:** `arks push` MUST refuse by default to push any revision with `conflict_ref.is_some()` to remote refs unless `--allow-conflicts` is passed for an explicit `refs/arks/fabric/*` staging namespace.

---

## 5. Pillar 3 — `K-Journal` + `arks-lease v2`: Hybrid Concurrency Engine

### 5.1 Lock-free MVCC Operation Journal

1. **Immutable Operation DAG:** Every state-mutating `arks` command creates:
   - An immutable `RepoView` snapshot (`views/<view_oid>`) capturing: all local/remote refs & bookmarks, active workspace working-copy OIDs, `ChangeUid -> Vec<CommitOid>` active map, active lease epoch token, and visible heads.
   - An immutable `Operation` node (`ops/<op_oid>`) referencing `parent_ops: Vec<OpOid>`, `view_oid`, `command_argv`, `actor_id`, `workspace_id`, `timestamp_utc`, and `description`.
2. **Lock-free multi-head commit:** Writing an operation writes `views/<view_oid>` and `ops/<op_oid>` via unique atomic `.tmp` rename (existing `arks` durability primitive), creates `heads/<op_oid>`, and unlinks replaced `heads/<parent_oid>`. Every durable Kinetic record is written as `fsync(file)`, `rename`, `fsync(parent directory)`; this is the default and the only mode for normal use. **Test switch (#945):** the environment variable `ARKS_TEST_FSYNC` set to `0`, `false`, `no`, or `off` makes these writes skip `fsync` while keeping the atomic rename, for test runs on storage where `fsync` costs tens of milliseconds (the same purpose as Git's `GIT_TEST_FSYNC`, <https://github.com/git/git/blob/master/t/README>). It is not a configuration option, gives no crash-durability guarantee, and MUST NOT be set by crash-durability gates (`G55`).
3. **CRDT Join Semilattice Convergence:** If two concurrent processes commit operations $O_1$ and $O_2$ from common ancestor $O_0$, both `heads/<O_1>` and `heads/<O_2>` exist safely without corruption. The next reader deterministically merges views via 3-way set/map join:
   - Disjoint ref/workspace updates merge cleanly with zero conflict.
   - Conflicting ref moves record a first-class **Ref Conflict** (preserves both targets until resolved).
   - Concurrent rewrites of the same `ChangeUid` record **Divergent Revisions** resolvable via `arks converge`.
4. **Universal Time-Travel & Visual Undo:**
   - `arks op log` inspects full repository history across all workspaces/agents.
   - `arks undo [N]` / `arks redo` / `arks op restore <op>` / `arks op revert <op>` atomically reverse any operation including working-copy snapshots.
   - `arks undo --preview` / `arks undo -i` renders a visual Smartlog diff (added/removed/restored nodes) prior to confirmation.
   - Global flag `--at-op <op>` executes any read-only query (`log`, `diff`, `status`, `show`, `revset`) against a historical repository snapshot without mutating working trees.
5. **Bounded Journal GC (`arks maintenance gc-journal`):** Compacts superseded operation history older than configurable retention window (`arks.journal.retain = "30d"`) into a checkpoint root operation and prunes unreachable `ops/`, `views/`, and `meta/` entries safely while respecting active leases.

### 5.2 Hybrid unification with `arks-lease v2`

| Concurrency Scenario | Mechanism Used | Outcome |
|----------------------|----------------|---------|
| Coordinated multi-agent swarm (10–500 agents on one repo) | **Scoped Intent Leases (`arks-lease v2`)** on path prefixes, ref shards, or `ChangeUid`s | Prevents conflicting edits *before* they happen; eliminates 50-way divergence storms |
| Uncoordinated / offline / cross-machine / container-crash concurrent commands | **Lock-free MVCC `K-Journal`** | Zero data loss, zero `.lock` deadlock corruption, deterministic CRDT convergence |
| Stock `git` interop on Canonical Git Plane | **Standard Git `*.lock` / `reftable` locks** | 100% stock-Git safety (`lease != skip Git locks` invariant preserved) |

---

## 6. Pillar 4 — `K-Scale`: `O(working-set)` Virtual Workspaces & `K-DAG`

### 6.1 Three-tier virtual workspace architecture (`arks ws`)

| Tier | Mode | Disk Overhead | Spawn Latency Target (design) | Mechanism (100% Clean-Room) |
|------|------|---------------|-------------------------------|-----------------------------|
| **Tier 1A** | **Headless In-Memory Workspace** (`arks ws exec --in-memory`) | **0 bytes** on disk | **<5 ms** (1,000 agents feasible on 1 host) | Virtual mutable tree overlay in RAM over `arks-store`; agents read/patch/diff/commit directly via CLI/API without touching the working filesystem |
| **Tier 1B** | **Instant CoW + Sparse Cone Workspace** (`arks ws spawn --cow`) | Only modified blocks | **<50 ms** | OS-native block-cloning (`FICLONE` Linux Btrfs/XFS, `clonefile(2)` macOS APFS, ReFS Windows) + `.arks/profiles/*.toml` sparse cone |
| **Tier 2** | **Userspace Virtual Filesystem** (`arks ws spawn --vfs`, optional `arks-vfs` feature) | Only accessed/edited files | **<20 ms** checkout on 1M-file repo | Clean-room pure-Rust VFS built strictly on public OS APIs: **Linux FUSE3**, **macOS FileProvider / FUSE-T**, **Windows ProjFS**; lazy blob fetch from local store or `arks serve` |
| **Tier 3** | **Physical Checkout + Native FS-Watcher** (universal fallback) | Checked-out cone | `O(changed files)` status/snapshot | Embedded OS watcher (`inotify`/`FSEvents`/`ReadDirectoryChangesW`) + hierarchical Merkle `dirstate-v2`; syncs `.git/index` lazily or on `git`-personality call |

### 6.2 Segmented Interval Commit-Graph (`K-DAG`)

1. Clean-room DAG acceleration index under `.git/arks/kinetic/dag/` (interoperable with and extending Git's standard `commit-graph` v2):
   - Assigns topological generation numbers + **Hierarchical Post-Order Interval Labels (`[entry, exit]`)** over flat linear segments so ancestry queries (`is_ancestor(a, b)`) execute in **`O(1)`** amortized time.
   - Maintains per-commit **Changed-Path Bloom Filters** (compatible with Git `commit-graph` v2) for sub-millisecond file-history and `absorb` ancestry scans.
   - Supports **Lazy Segment Streaming** from `arks serve` (`arks-kinetic-v1` capability): cloning a multi-million-commit monorepo downloads only compact DAG segment headers + active working cone (`O(merges + working set)`), fetching older commit/tree/blob objects strictly on demand.

### 6.3 In-repo versioned sparse profiles

Repositories MAY commit declarative sparse checkout profiles at `.arks/profiles/<name>.toml` (specifying include/exclude path cones and optional `extends = [...]` inheritance). `arks clone --profile <name>` and `arks ws spawn --profile <name>` bind the workspace to the tracked profile and auto-refresh materialized cones when the profile evolves.

---

## 7. Pillar 5 — `K-Flow`: Adaptive Working Copy, Kinetic UX & Revsets

### 7.1 Personality isolation & Guarded Auto-Snapshotting

1. **`git` & `gh` personalities:** 100% classic Git staging area (`index`) and `v1.x` behavior. Zero changes to `alias git=arks` or `alias gh=arks`.
2. **Kinetic workspace mode** (opt-in via `arks init --kinetic`, `arks kinetic enable`, or default on `arks ws spawn`):
   - **Working-copy-as-draft (`@`):** Commands automatically snapshot modified working files into the current ephemeral draft revision `@` (eliminating `stash` and dirty-tree switch errors).
   - **Three Safety Gates (preventing auto-snapshot footguns):**
      1. *Size Fence:* Untracked files exceeding `arks.snapshot.max-file-bytes` (default `10 MiB`) are NOT auto-tracked; `arks` emits an actionable warning pointing to `arks lfs track <path>` or `.gitignore`.
      2. *Secret Quarantine:* Built-in high-precision pattern guard (private key headers, `.env*`, common token formats — configurable via `arks.snapshot.secret-guard = warn|block`) refuses/quarantines suspicious untracked secret files before they ever enter `.git/objects/`.
      3. *Build-System HEAD Stabilization:* `.git/HEAD` and `.git/index` only update on explicit commit/switch/Git-personality boundaries (not on every speculative working-copy snapshot), preventing spurious rebuild cascades in Cargo/Bazel/Mozilla-style build systems!
   - **Optional Draft Lens (Selective Staging Compatibility):** Users who prefer partial staging can use `arks split -i`, `arks squash -i`, OR classic `arks add -p` without mode friction.

### 7.2 Orthogonal Kinetic commands (native `arks` personality)

| Command | Clean-Room Behavioral Contract |
|---------|--------------------------------|
| `arks sl` / `arks log --smart` | Renders concise Smartlog: trunk anchors + user/agent mutable stacks + `ChangeUid` prefixes + conflict badges + bookmarks; elides irrelevant trunk commits |
| `arks sl --live` | Super-Smartlog: overlays live PR numbers, review verdicts, and CI check status from `arks serve` / GitHub / GitLab (async cached) |
| `arks draft [base]` | Creates a new anonymous draft revision atop `base` (default `@`), switching `@` cleanly without requiring a branch name |
| `arks next` / `arks prev` | Navigates up/down a commit stack effortlessly |
| `arks amend [--to <rev>]` | Amends `@` (or targets any ancestor `<rev>`) and automatically restacks all mutable descendants (non-blocking via `K-Merge`) |
| `arks absorb [-n\|--dry-run]` | Clean-room line-origin ancestry algorithm: traces each working-copy hunk back through mutable stack ancestors via `xdiff` + blame mapping; automatically folds unambiguous hunks into their owning ancestor commits and auto-restacks |
| `arks split` / `arks fold` | Splits one revision into two (by path or interactive hunks) or folds adjacent revisions while preserving lineage in `meta/` |
| `arks compose <rev1> <rev2> ...` | Creates a multi-parent integration workspace ("megamerge") over N independent streams or N agent outputs; edits can be routed back to the owning parent via `arks absorb` / `arks amend --to` |
| `arks converge [<change_uid>]` | Resolves divergent revisions of a `ChangeUid` using algebraic merge + optional agent synthesis |
| `arks history export\|import\|sync\|status` | Exports, imports, and optionally syncs portable per-commit history metadata via standard `refs/notes/arks/meta` (`git-notes(1)`) |

### 7.3 Kinetic Revsets & Filesets (`arks-revset`)

Clean-room recursive-descent parser + cost-based optimizer evaluating over `K-DAG` and `K-Store`:

- **Core Revset Operators:** `@` (working draft), `x-` (parents), `x+` (children), `::x` (ancestors), `x::` (descendants), `x..y` (`::y & ~::x`), `x::y` (DAG range), `|` (union), `&` (intersection), `~` (negation).
- **Core Revset Predicates:** `trunk()`, `mutable()`, `immutable()`, `heads(x)`, `roots(x)`, `conflicts()`, `divergent()`, `mine()`, `author(pat)`, `description(pat)`, `file(fileset)`, `bookmark(pat)`, `lane(name)`, `lanes()`, `change(uid)`, `agent(id)`, `verified()`, `unverified()`, `leased()`.
- **Lane Head Spelling (#906):** `lane(<name>)` resolves to the head commit of the named virtual lane and `lanes()` to the heads of all lanes. Every command that accepts a revset or a single revision (`arks revset`, `arks sl -r`, `arks swarm integrate`, `arks lane create --from`, `arks ws spawn --from`, `arks sandbox fork --from`) accepts it. An unknown lane name is an error, not an empty set. Git-shaped verbs that resolve a Git revision (`arks show`, positional `arks log`, `arks diff`, `arks rev-parse`, and the other verbs sharing that resolver, including `lane(<name>)~1` and `main..lane(<name>)`) also resolve the exact single-commit spelling `lane(<name>)` to the lane head, but only as a last resort that keeps stock-Git behaviour: Kinetic Mode must be enabled in the repository, ordinary Git revision resolution (refs, object names) must already have failed, and no path of that literal name may exist; otherwise, and for an unknown lane name, each verb keeps its existing Git error (#953). `lanes()` is a set and stays revset-only. The label `lane:<name>` that `arks sl` prints is display-only and is not a revision spelling, because `<rev>:<path>` is Git syntax for a path inside a tree.
- **Core Filesets:** Path globs, `root:<path>`, union/intersection/difference (`src/** & ~**/*.generated.rs`).

### 7.4 Option C — Two-Tier Hybrid CLI Surface & Agent Governance Contract (`v2.0`)

To serve classic Git drop-in adopters, daily stacked-diff developers, and autonomous multi-agent orchestrators without namespace clutter or discoverability gaps, native `arks` personality exposes a **Two-Tier Hybrid CLI** (100% backward-compatible with all `v2.0` flat verbs; `git` and `gh` personalities remain strictly isolated):

1. **Universal Canonical Umbrella (`arks kinetic <subcmd>`):**
   - `arks kinetic` acts as the complete, self-documenting namespace for **every** `v2.0` capability: lifecycle/admin (`enable`, `disable`, `status`, `gc-journal`, `history`), advanced/cloud (`compose`, `converge`, `fabric`), AND transparent forwarding to every Kinetic workflow and multi-agent verb (`sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `undo`, `redo`, `op`, `conflict`, `revset`, `stack`, `history`, `ui`, `workspace`/`ws`, `sandbox`, `swarm`, `lease`, and `view` (Design, [[adr:root/20261221071212]])).
   - `arks kinetic --help` prints the complete `v2.0` map in one screen, providing a single entry point for new adopters and allow-listable permission policies (`arks kinetic *`) for enterprise/agent governance.
2. **Curated First-Class Shortcuts (Tier 1) vs Umbrella-Primary Verbs (Tier 2):**
   - **Tier 1 (Daily Flow & Stacks):** `sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `undo`, `redo`, `op`, `conflict` (`list|inspect|resolve`), `revset`, `stack`, `history`, `ui` remain first-class two-token commands in `arks --help`.
   - **Undeclared arguments (#983):** a Kinetic verb MUST reject an argument it does not declare with a usage error (exit 2, `unexpected argument`) before it changes anything. In particular `--dry-run` on a verb that has no preview (`lane apply`, `lane unapply`, `kinetic gc-journal`) MUST NOT run the action; `kinetic status` and `conflict list` reject unknown flags as the other verbs do.
   - **Tier 1 (Multi-Agent & Coordination):** `workspace` (canonical full noun; `ws` preserved as first-class shorthand alias), `sandbox`, `swarm`, and unified `lease`.
   - **`view` (Design, [[adr:root/20261221071212]]):** `arks view create|run|list|discard`, and `arks view store freeze` from step (c) of that ADR, `Personality::Arks` only, each with `--json`, join this tier. Step (b) of that ADR ships `create --rev`, `list` and `discard`; `view run` is present from step (b) and MUST refuse with a message naming step (d) until step (d) ships. A view is not a workspace tier and `ws spawn` keeps its meaning. `arks kinetic view` forwards to it (item 1). `view create` enables Kinetic Mode as `workspace spawn` does; `view list` is a read-only inspection command under item 5 and creates nothing; with Kinetic Mode disabled, `view list` still lists existing views and `view discard` still removes one, as `workspace list` still lists workspace records. Verb counts in `AGENTS.md` and `docs/` change only in the ADR's final phase.
   - **Tier 2 (Umbrella-Primary in `--help`, Flat Aliases Preserved):** `enable`, `disable`, `status`, `gc-journal` (also exposed as `arks maintenance gc-journal`), `compose`, `converge`, `fabric` are taught canonically under `arks kinetic <cmd>` while keeping flat `arks compose` / `arks converge` / `arks fabric` working for backward compatibility.
3. **Unified `arks lease` Surface:**
   - Unifies `v1.x` durable resource leases (`grant|inspect|expire`) and `v2.0` Scoped Intent Leases (`acquire|check|release|list`, `--path`, `--change`, `--ttl`, `--intent`, `--json`) under one `arks lease` noun (`arks kinetic lease` forwards transparently). `ARKS_PERSONALITY=git` preserves `v1.x` durable lease behavior unchanged.
4. **Help, Introspection (`arks help --json`), Completions & Diagnostics:**
   - Top-level `arks --help` organizes commands into five clear domains (Classic Git, Kinetic Daily Flow & Stacks, Multi-Agent & Workspaces, Kinetic Admin & Advanced, Forge / Server & Ops) and distinguishes `arks ui` (browser Kinetic Graph) from `arks gui` (terminal git-gui) and `arks agent` (LLM review bot) from `arks sandbox`/`swarm` (multi-agent VCS).
   - Every Kinetic verb and nested subcommand (`arks workspace spawn --help`, `arks sandbox fork --help`, `arks kinetic disable --help`, `arks history --help`, etc.) emits accurate, consistent `Usage:` help (never falling back to generic `git-<cmd>(1)` text).
   - `arks help --json` returns a machine-readable catalog of tiers, commands, aliases, subcommands, personalities, and `--json` support for zero-shot AI agent discovery.
   - `arks completion` (bash/zsh/fish/pwsh), fuzzy typo suggestions (`Did you mean?`), and `arks doctor` (text + `--json`) cover all `v2.0` commands and Kinetic repo state. `arks doctor` MUST report per-lane findings as warnings (text `warning:` lines and `repository.kinetic.warnings` in `--json`): a missing `refs/arks/lanes/<name>` for a lane with commits, a lane base or head commit that is not in the object store, and applied lane content that is absent from the working tree, each with the `arks lane repair` command that addresses it where one exists. The check is read-only (it records no journal operation) and does not change the exit code (#998).
5. **100% `--json` Symmetry & Read-Only OD-1 Safety:**
   - Every Kinetic command and unified `lease` subcommand supports `--json` structured output.
   - Read-only Kinetic inspection commands (`arks sl`, `arks revset`, `arks conflict list|inspect`, `arks op log`, `arks kinetic status`, `arks history status`, `arks fabric list`, `arks stack status`, `arks sandbox list`, and `arks view list` (Design, [[adr:root/20261221071212]])) MUST NOT silently create `.git/arks/kinetic/` when run inside a repository where Kinetic Mode is disabled (OD-1); they emit a clean non-mutating status/guidance response instead. Explicit/auto-enable commands (`init --kinetic`, `kinetic enable`, `workspace spawn`, `sandbox fork`) retain their OD-1 activation behavior.
6. **Zero Internal Governance Jargon on User-Facing CLI (Rule 80):**
   - End-user `--help`, stdout, and stderr MUST NOT leak internal Specfold/program tokens (`[[sot:...]]`, `[[adr:...]]`, `M13 Cd-1`, `AGENT-003`, `FS6`, `FS7`, `B4 Docker receipt`, or stale `Partial; not Claimed` labels on verified surfaces).

---

## 8. Pillar 6 — `K-Forge`: Visual Graph UI, Stacked PRs, Commit Fabric & Push-Rebase

All `K-Forge` capabilities run inside the **single `arks` binary** (`arks ui` for local browser launch; `arks serve` for team/self-hosted deployments) with **zero Node.js / Python / external CDN dependencies**.

### 8.1 Embedded Zero-Node Interactive Kinetic Graph UI (`arks ui` & `arks serve`)

- Served via `arks-server` with strict CSP (`default-src 'self'`), progressive SSR + lightweight embedded SVG/Canvas interactive graph client compiled into `arks`.
- Capabilities:
  1. Live interactive Smartlog DAG with drag-and-drop non-blocking rebasing (works even with dirty working copy or active conflicts thanks to `K-Merge` + `K-Flow`!).
  2. Visual stacked-diff viewer showing per-commit diffs, inter-diff across `ChangeUid` versions (evolution diff), and inline review threads.
  3. Visual `undo` timeline scrubber bound to `K-Journal` (`op log`).
  4. Real-time **Multi-Agent Swarm Topology View** showing active workspaces (in-memory/CoW/VFS), scoped leases, speculative sandboxes, attestation badges, and conflict hotspots.

### 8.2 Forge-Agnostic Native Stacked PRs (`arks stack`)

- `arks stack submit` pushes a stack of mutable commits as linked Pull Requests:
  - **Against `arks serve`:** First-class native `Stack` and `StackItem` objects in `ForgeStore` (single-click stack merge queue, inter-commit diff navigation, automatic base retargeting on land).
  - **Against GitHub / GitLab (via native `arks-hub`):** Automatically creates/updates per-change tracking branches (`arks/stack/<change-uid>`), configures cascading base branches, injects synchronized stack navigation tables and `<!-- arks:meta {...} -->` markers in PR descriptions, and auto-retargets remaining PRs when bottom commits merge!
- `arks stack sync` fetches upstream trunk, detects landed changes by `ChangeUid` / `Arks-Change-Id` trailer or patch-ID equivalence, archives landed drafts, and auto-restacks remaining open stack commits.

### 8.3 Open-Source Commit Fabric & Server-Side Atomic Push-Rebase

1. **Commit Fabric (`arks.fabric.enabled = true`, opt-in):**
   - Asynchronously mirrors local draft revisions and `KineticEnvelope`s to `arks serve` under a private actor namespace (`refs/arks/fabric/<actor>/<change-uid>`) via negotiated Protocol v2 capability `arks-kinetic-v1` (or HTTPS batch endpoint).
   - Enables zero-loss recovery on laptop/pod crashes, seamless cross-machine resume (`arks switch <change-uid>`), and instant teammate/agent handoff without polluting public branches.
2. **Server-Side Atomic Push-Rebase (`arks push --onto <target-branch>`):**
   - When pushing to `arks serve` with `--onto main`, the server validates auth/policy, executes an in-memory `K-Merge` rebase of the pushed commits atop the live `main` tip, verifies zero conflicts (or rejects cleanly with a structured conflict report), runs configured fast pre-land checks/merge queue hooks, and atomically advances `main`.
   - Eliminates N-agent push-race rejection storms without requiring client-side pull-rebase-retry loops!

---

## 9. Pillar 7 — `K-Agent`: Agent-Native Revision Substrate

Elevates `arks` from "Git compatible with agents" to **the native revision fabric for autonomous coding agent swarms**:

1. **Speculative Ephemeral Sandboxes (`arks sandbox`):**
   - `arks sandbox fork --count N [--from <rev>] [--in-memory|--cow] [--recurse-submodules | --submodules <none|init|share>]` spawns N isolated candidate sandboxes in milliseconds; `--cow` materializes initialized submodules when requested, and `arks sandbox commit` captures live submodule `HEAD` OIDs verbatim as `160000` gitlinks without recursing into nested `.git` trees.
   - **A workspace with a directory (`--cow`, `--physical`):** `arks sandbox commit` MUST commit the files of the directory, under the lock of its index and on top of the commit that the directory is at, also after `arks ws exec` has worked there. A tracked file that a sparse profile or checkout leaves out of the directory stays in the commit. A file that `.gitignore` names stays out, as with `arks add`, unless it is tracked or was given by name to `arks ws exec` or `arks sandbox write`. The line ends are stored as `arks add` stores them. `arks sandbox write` writes into the directory. Only a workspace without a directory commits its overlay.
   - **What a release left in the overlay:** 2.2.5 and before could put an edit into the overlay alone. The first `arks sandbox commit` of a workspace with a directory writes it into the directory where the file is still the one that the overlay began with, and otherwise MUST refuse, name the file and write nothing. It MUST refuse too when the last commit of the record is not in the directory.
   - **A name that is taken:** `arks sandbox fork`, and `arks_sandbox_spawn` over MCP, MUST refuse as `arks ws spawn` does before anything is made when a workspace of one of the names exists, and `--cow` also when a directory that it would write into is not empty.
   - `arks sandbox eval <id> [--confinement <auto|strict|none>] [--allow-network] [--pass-env <NAME>] [--timeout-secs <N>] [--max-memory-mb <N>] -- <cmd>` runs verification commands with OS-level confinement (Linux `bwrap` mount/PID/IPC/UTS/net namespaces with read-only `/` and `.git`/`$GIT_COMMON_DIR`, RW sandbox dir, secret dotdir masking; Linux Landlock ABI v1-v3 fallback when `bwrap` is unavailable; macOS `sandbox-exec` Seatbelt; plus secret env scrubbing, `PR_SET_NO_NEW_PRIVS`, `RLIMIT_CORE=0`/optional `RLIMIT_AS`, and bounded wall-clock timeout) and writes an immutable, SHA-256-chained **Verification Attestation** (`exit_code`, `stdout_digest`, `tree_oid`, `change_uid`, `policy_id`, and cryptographically committed `ConfinementAttestation`) into `.git/arks/kinetic/attestations/`. `--confinement strict` fails closed before execution if OS confinement cannot be enforced, and `has_valid_confined_attestation` rejects unconfined/degraded attestations.
   - `arks sandbox promote <id>` atomically promotes the winning sandbox revision into the active stack/branch via `K-Journal` and archives discarded candidates (still auditable via `op log`).
   - **Promote keeps the directory:** `arks sandbox promote`, also over MCP, MUST refuse before anything moves when the directory of the workspace holds edits that are not committed, by the check of `arks ws remove`, or a commit that is not promoted. The error names the files and `arks sandbox commit`. The same holds for an edit in the overlay of a workspace without a directory, where the promotion over MCP commits the overlay instead. `--force` promotes and deletes the directory with them; MCP has no such option.
   - **Promote keeps local work (#995):** `arks sandbox promote` writes into the working tree only the paths that differ between the checkout's commit and the promoted commit. Uncommitted edits and applied virtual-lane content on other paths MUST stay in place. When a path the promote changes holds working-tree content that matches neither side, the promote MUST refuse before it moves a ref and name the paths (the same rule `arks swarm integrate` follows since #859).
2. **Structured Intent & Provenance Envelopes:**
   - Agents pass `--intent <json|text>` and `--task <id>` (or `ARKS_AGENT_*` env vars) so every revision records *why* it changed and *what proofs passed*, queryable via `arks log -r 'agent("*") & verified()'`.
3. **Headless Server Commit API (`arks serve` `/api/v1/repos/{owner}/{repo}/kinetic/*`):**
   - Allows stateless cloud coding agents with **zero local checkout** to read trees/blobs, submit structured patches or file sets, perform server-side algebraic merges/conflict checks, attach verification attestations, and create signed commits or stacked PRs over HTTPS with scoped RBAC tokens.
4. **Multi-Agent Swarm Fan-In (`arks swarm integrate <revset> --onto <target>`):**
   - Composes N completed agent revisions using `K-Merge` algebraic lattice: non-overlapping changes collapse cleanly in one atomic batch; genuine overlapping edits produce a minimal structured conflict set with automatic delegation descriptors for a conflict-resolver agent or human reviewer. By default, concurrent gitlink bumps fail closed with a structured conflict; opt-in `--gitlink-ff` fast-forwards linear submodule advances along submodule commit ancestry while still failing closed on divergent submodule histories.

---

## 10. Workspace crate ring extension (normative placement)

Preserves the strict inner→outer acyclic dependency law of [[sot:root/crate-architecture]]:

| Crate | Ring | Status | Responsibility & Dependency Law |
|-------|------|--------|---------------------------------|
| `arks-kinetic` | **4–5** | Verified (`v2.0`) | `K-Store` (`meta/`, `conflicts/`, `notes_history`), `K-Merge` (algebraic conflict lattice), `K-Journal` (MVCC op-log & CRDT view join), `K-DAG` (segmented interval graph), `dirstate-v2`, `absorb`, `mem_ws`, `cow_ws`, `attest`. Depends ONLY on Rings 0–4. Zero CLI, remote, server, `gix`, or CELIR. |
| `arks-revset` | **5** | Verified (`v2.0`) | Clean-room Revset & Fileset parser, AST, cost-based optimizer, and evaluator over `arks-kinetic` + `arks-repo`. Zero I/O side effects. |
| `arks-vfs` *(optional feature)* | **6** | Verified (`v2.0`, opt-in `--features vfs`) | Clean-room pure-Rust virtual tree projection, FUSE v7 frame dispatch, OS CoW/reflink helper, and FS watcher. Feature-gated (`--features vfs`) preserving minimal static musl builds. Kernel `/dev/fuse` mount remains host-gated (`dev_fuse_kernel_mount_available: false` in container). |
| `arks-lease` | **6** | Verified (`v2.0`) | Adds Scoped Intent Leases (path-prefix & `ChangeUid` domains) and `K-Journal` epoch binding. |
| `arks-protocol` / `arks-remote` | **5–6** | Verified (`v2.0`) | Negotiated Protocol v2 capability `arks-kinetic-v1` (lazy `K-DAG` segments, `KineticEnvelope` exchange, Commit Fabric sync, `push --onto`). |
| `arks-server` | **6** | Verified (`v2.0`) | Embedded Zero-Node Interactive Kinetic Graph UI (`arks ui` & `arks serve`), native Stacked PR store, Commit Fabric receiver, Server-Side Atomic Push-Rebase, Headless Agent Commit API. |
| `arks-hub` | **7 (internal lib)** | Verified (`v2.0`) | Forge-agnostic Stacked PR orchestration for `arks serve`, GitHub, and GitLab + live CI/review badges for `arks sl --live`. |
| `arks` | **7 (sole bin)** | Verified (`v2.0`) | Kinetic commands (`sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `compose`, `converge`, `undo`, `redo`, `op`, `conflict`, `revset`, `ws`, `push --onto`, `fabric`, `stack`, `history`, `ui`, `sandbox`, `swarm`) exposed strictly under native `arks` personality; `git`/`gh` personalities unchanged. |

---

## 11. Explicit non-goals

1. Breaking `alias git=arks`, `alias gh=arks`, or `git fsck --full --strict` interoperability on any repository.
2. Introducing a second published binary (single release = `arks` only).
3. Adopting GPL-2.0 code, `gix`, CELIR, Node.js, or Python runtimes.
4. Shipping a proprietary distributed consensus database (Raft/ZooKeeper/Mononoke-clone) as a prerequisite for local or single-node `arks serve` operation.
5. Embedding heavy LLM orchestration frameworks inside core Rings 0–5 (core provides deterministic revision/attestation primitives; LLM review stays isolated in Ring 7 `arks-agent`).

---

## 12. Locked Open Decisions (`OD-1`–`OD-5`)

| # | Decision | Locked Default (`v2.0`) | Status |
|---|----------|-------------------------|--------|
| **OD-1** | Default workspace mode for `arks init` | Classic Git-compat default on `arks init`; opt-in via `arks init --kinetic` / `arks kinetic enable`; automatic ON for `arks ws spawn` and `arks sandbox` | Locked & Verified |
| **OD-2** | Portable `ChangeUid` representation on third-party Git remotes | Optional standard Git commit trailer `Arks-Change-Id: <crockford-base32>` | Locked & Verified |
| **OD-3** | `arks-vfs` Tier 2 OS-API VFS shipping posture | Optional Cargo feature (`--features vfs`) preserving minimal static musl builds; Tier 1A/1B/3 included by default | Locked & Verified |
| **OD-4** | `arks ui` frontend technology under zero-Node strict-CSP rule | Single-binary embedded Zero-Node strict-CSP Rust SSR + `include_bytes!` lightweight SVG/Canvas client | Locked & Verified |
| **OD-5** | Clean-room Git pin posture during `v2.0` rollout | Maintain `2.39.5` non-regression oracle pin during `G40–G49` verification | Locked & Verified |

---

## 13. Clean-Room Verification Receipts (`v2.0` Branch — `G40–G49` PASS)

All ten `v2.0` verification gates passed inside Docker clean-room (`arks-verify-m1:0.1.0`, stock `git version 2.39.5`) on dedicated branch `v2.0` with `0` OSV.dev CVEs (`140/140` packages), `0` license/IP violations, `0` production `.unwrap()`/`todo!()` in `v2.0` crates, and `0` `v1.x` non-regression failures:

| Gate | Scope | Authoritative Docker Receipt (`in_docker: true`) | Verdict |
|------|-------|--------------------------------------------------|---------|
| **G40** | Clean-room IP, `Apache-2.0 OR MIT`, 0 GPL/`gix`/CELIR/spawns | `.spec/evidence/20261129161000-v200-g40-cleanroom-ip/receipt.json` | PASS |
| **G41** | Dual-plane `K-Store` + 1,000-op interop `git fsck --full --strict` | `.spec/evidence/20261129162000-v200-g41-dual-plane-fsck/receipt.json` | PASS |
| **G42** | Algebraic `K-Merge` properties + 64-process `K-Journal` MVCC storm | `.spec/evidence/20261129162500-v200-g42-algebraic-mvcc-stress/receipt.json` | PASS |
| **G43** | `K-Flow` UX, Guarded Auto-Snapshot, Revsets, Leases v2, personality isolation | `.spec/evidence/20261129164000-v200-g43-kinetic-ux-and-personality/receipt.json` | PASS |
| **G44** | 100-agent concurrent Tier 1A/1B workspace scale + `arks ws` | `.spec/evidence/20261129170000-v200-g44-100agent-workspace-scale/receipt.json` | PASS |
| **G45** | Monorepo `K-DAG` (100k commits), Merkle `dirstate-v2`, `arks-vfs` projection | `.spec/evidence/20261129170500-v200-g45-monorepo-kdag-scale/receipt.json` | PASS |
| **G46** | Protocol v2 `arks-kinetic-v1`, Commit Fabric, 32-agent `push --onto`, Stacked PRs | `.spec/evidence/20261129172000-v200-g46-fabric-push-onto/receipt.json` | PASS |
| **G47** | Zero-Node `arks ui` & `/graph`, drag-drop rebase, DAST (0 findings), Keep-Alive `fd_delta=0` | `.spec/evidence/20261129175500-v200-g47-stacked-pr-and-ui-security/receipt.json` | PASS |
| **G48** | 24-agent autonomous swarm (12 sandboxes + 12 headless cloud), chained attestations, RBAC | `.spec/evidence/20261129182000-v200-g48-autonomous-swarm-e2e/receipt.json` | PASS |
| **G49** | Integrated prerelease: `G40–G48` + `0/140` OSV CVEs + `--features vfs` + `v1.x` non-regression | `.spec/evidence/20261129190000-v200-g49-integrated-prerelease/receipt.json` | PASS |
| **G49 (post-sync)** | Post-`origin/main` (`v1.3.0` + `P0–P5` + `S1–S6`) sync verification (`0/140` OSV CVEs, `git fsck`, `v1.x` non-regression) | `.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json` | PASS |
| **CLI UX & Adaptive Factory (`U1–U8`)** | Option C Two-Tier Hybrid CLI, Adaptive `CommandFactory`/`CommandRegistry`, `arks help --json`, unified `lease`, OD-1 read-only safety, `65/65` help cases, `0` leaked tokens, `G40` (`0` violations), `K1–K6` `6/6` PASS | `.spec/evidence/20261130034205-v200-cli-ux-governance/receipt.json` · `report.md` | PASS |
| **Zero-Coercion Cross-Mode Interop, Canonical Layout & Portable Notes (`G50–G54` + `U1–U8` + `K1–K6`)** | Colocated `HEAD`+index sync, `arks kinetic disable --purge`, `.git/arks/kinetic/` + `refs/arks/keep/` cutover, `.arks/`↔`.github/` 100% symmetry, `refs/notes/arks/meta` + `notes.rewriteRef` + `arks history`, `RefUpdateGate` & server hardening (`396/396` clean-room Cargo tests, `72/72` help cases, `128` `help --json` cmds, `git 2.39.5` shell oracle, `G40` `0` violations, `K1–K6` `6/6` PASS) | `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json` · `report.md` | PASS |

### 13.1 Docker Cgroup Reliability, Stability & Performance Receipts (`v2.0` Release Binary)

Measured against the compiled `v2.0` release binary (`target/release/arks`) inside cgroup-isolated Docker containers (`in_docker: true`, stock `git version 2.43.0`, `--cpus=2`, `--memory=768m`, `--nofile=1024:1024`):

| Benchmark Suite | Scope | Key Measured Results | Authoritative Receipt (`in_docker: true`) | Verdict |
|---|---|---|---|---|
| **Kinetic Benchmark (`K1–K6`)** | `K-Flow` latencies, `K-Merge` non-blocking conflicts, 100 Tier 1A workspaces, 32-agent `push --onto`, 256-req UI Keep-Alive soak, 24-agent swarm (12+12) | **6/6 PASS**; `sl` p50 `5.76ms`, `revset` p50 `4.64ms`, `undo` p50 `17.53ms`; 100 Tier 1A ws `45.37 spawn/s` (`0` cross-contamination); **32/32** `push --onto` (`0` rejects, `19.16 commits/s`); UI Keep-Alive p50 **`0.51ms`** / p99 `1.84ms` (`256/256` 200, `96/96` CSP); **24/24** swarm converged in **`1,282.32ms`** (`12/12` cloud HTTP 201); `fd_delta=0`, `.tmp=0`, peak RSS `24.1 MiB`, `git fsck` OK (re-verified post-`G50–G54` cutover: **6/6 PASS**, `sl` p50 `6.13ms`, `revset` p50 `5.08ms`, UI p50 `0.57ms` / p99 `1.98ms`, `fd_delta=0`, peak RSS `24.18 MiB`) | `.spec/evidence/20261130022149-v2-0-kinetic-bench/receipt.json` · `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/kinetic-bench-k1-k6.json` | PASS |
| **24-Workload Scale Suite** | 16 workloads on 10,002-file monorepo + 8 workloads on 1,000-commit packed history vs stock `git 2.43.0` | **21/24 `<= 1.00×`** Git (**16/16** on 10k monorepo: `add` `0.36×`, `commit` `0.22×`, `repack 10k` `0.31×`, `checkout` `0.48×–0.63×`, `clone` `0.60×`, `status` `0.61×`), **`0 > 1.20×`**, geomean **`0.73×`**, 1,000-commit pack ratio **`0.98×`** (`637 KB` vs `653 KB`), peak RSS **`22.1 MiB`**, `git fsck` + `verify-pack` PASS | `.spec/evidence/20261130021459-v2-0-scale-bench/receipt.json` · `report.md` | PASS |
| **Overload, Chaos & 5-Min Soak (`S1–S6`)** | 100-agent `.git` contention, 320-client HTTP/Slowloris/413 storm, 340-client 5-protocol Forge storm, 10k monorepo cap, `SIGKILL ×3`/`ENOSPC`/`NOFILE=128`/`SIGHUP ×10` chaos, 300s mixed soak | **6/6 PASS · 0 open findings**; 100/100 coordinated commits (`71.13 commits/s`, `0` lock errs); `48/48` Slowloris evicted (`408`), `16/16` bombs blocked, `1,061/1,061` `503 Retry-After`; `180/180` Forge writes (`0` lost); `10/10` 10k monorepo ops faster (`0.18×–0.99×`); `SIGKILL ×3` `71/71` persisted (`0` orphan `.tmp`), `ENOSPC` fail-closed, `NOFILE=128` survived; 300.17s soak: **46,669/46,669** HTTP 200, **1,304/1,304** Forge writes (`0` lost), `196` pushes, `196` LFS, `142` SSH, `9` `SIGHUP`s, `p95` `2.00ms` → `1.58ms`, peak RSS `16.4 MiB`, **`fd_delta=0`**, `git fsck` OK | `.spec/evidence/20261130022115-v2-0-stress-s1-s6-zero-findings/receipt.json` · `findings.json` · `telemetry.csv` · `report.md` | PASS |

---

## 14. Zero-Coercion Cross-Mode Interoperability & Lossless Round-Trip Contract (`v2.0`)

**Honesty class (this section): VERIFIED ON `v2.0` BRANCH — DOCKER CLEAN-ROOM `G50–G54` PASS (`.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json`).** `main` and `v1.0` remain strictly frozen pending Level A2 owner promotion.

When security-regulated environments that mandate stock `git` coexist with external developers or autonomous agent swarms adopting `arks` Kinetic, `arks` MUST NEVER force adoption on any participant, server, CI runner, or repository. Both directions — **Classic `git` → Kinetic** and **Kinetic → Classic `git`** — MUST be lossless, auditable, and repeatable.

### 14.1 Colocated `HEAD` + `.git/index` Synchronization & Exact External Reconciliation (`BS-9`)

1. **Explicit boundary sync:** Every state-mutating or navigation Kinetic command (`draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `compose`, `converge`, `undo`, `redo`, `op restore`, `op revert`, `sandbox promote`, `swarm integrate`, `clone --profile`) MUST atomically synchronize `.git/index` to `tree(@)` alongside working-tree materialization:
   - Anonymous draft creation (`draft`) and stack navigation (`prev`/`next`) MUST move `.git/HEAD` to a clean **detached `HEAD = @`** so `refs/heads/<branch>` stays unpolluted while `git status`, `git diff`, and `git log` observe the exact working-copy revision `@`.
   - Commands that advance or rewrite a checked-out branch tip (`amend` when tip matches branch, `sandbox promote --onto <cur>`, `swarm integrate --onto <cur>`, `undo`/`op restore`) MUST update `refs/heads/<cur>`, `.git/HEAD`, and `.git/index` atomically so `git diff --cached` NEVER stages inverted deletions (`D`).
2. **Read-only `arks sl` default:** `arks sl` defaults to read-only inspection (no implicit working-copy snapshot mutation after stock `git` commands); `--snapshot` explicitly opts into snapshotting.
3. **Exact `reconcile_external_git`:** When external stock `git` moves `HEAD` or refs:
   - Update `view.workspaces[current_ws_id]` to the new `HEAD` OID so subsequent Kinetic commands never overwrite external commits with phantom snapshots.
   - Synthesize `Visibility::Public` for trunk/branch commits (`refs/heads/*`, `refs/remotes/*`), pass `Some(old_oid)` when an existing ref moves (eliminating false divergence on `git commit --amend`/`rebase`), remove deleted ref tips from `visible_heads`, ignore `refs/stash`, `refs/arks/*`, `refs/notes/arks/*`, and non-commit tag OIDs, and preserve `RefState::Conflicted`.

### 14.2 Lossless Off-Ramp & Round-Trip Lifecycle (`arks kinetic disable`, `BS-1`)

1. **`arks kinetic disable [--branch <name> | --detach] [--purge] [--json]`:**
   - Fails closed if the active working copy `@` or active stack contains unresolved algebraic conflicts (`conflict_ref.is_some()`), unless explicitly confirmed/exported.
   - If `@` is an anonymous draft not pointed to by a branch ref, materializes it onto `--branch <name>` (or clean detached `HEAD` with `--detach`) and synchronizes `.git/HEAD`, `.git/index`, and working tree.
   - Removes all `refs/arks/keep/*` internal refs and clears Kinetic-managed `transfer.hideRefs`/`log.excludeDecoration` entries when `--purge` is set.
   - Default `disable` marks `.git/arks/kinetic/format` disabled (preserving `op log` for re-enabling); `--purge` removes `.git/arks/kinetic/` and `.git/arks/leases/intent.json` completely, leaving a pure Git repository passing `git fsck --full --strict` with zero Kinetic refs or sidecars.
2. **Re-entry:** Re-running `arks kinetic enable` after arbitrary stock-`git` work cleanly imports interim commits, branches, tags, and `refs/notes/arks/meta` metadata without data loss.

### 14.3 Internal Ref Isolation & Bounded GC Lifecycle (`BS-5`)

1. **Zero wire leakage:** `refs/arks/*` (`refs/arks/keep/*`, `refs/arks/fabric/*`) MUST NOT be advertised by `arks serve` (Smart HTTP v1/v2, SSH, `arks daemon`, dumb HTTP) and MUST NOT be pushed by `arks push --mirror`. `arks serve` `receive-pack` MUST reject external writes/deletes under `refs/arks/*`. `arks kinetic enable` sets `transfer.hideRefs = refs/arks/`, `log.excludeDecoration = refs/arks/`, `notes.rewriteRef = refs/notes/arks/*`, `notes.rewrite.amend = true`, and `notes.rewrite.rebase = true` in repo-local `.git/config`.
2. **Commit-backed GC reachability & pruning:** Conflict input trees MUST NOT be pinned as raw tree OIDs directly under `refs/arks/keep/*` (use commit-backed GC pin objects so every Git ref targets a valid commit). Every Kinetic rewrite (`stack sync`, `ui rebase`, `swarm integrate`, `resolve_and_propagate`, predecessor commits) MUST remain GC-reachable until pruned by `arks maintenance gc-journal` (alias `arks kinetic gc-journal`), which respects active leases and `arks.journal.retain`, creates an immutable checkpoint op (never mutating existing `ops/<id>.json`), and prunes unreachable `ops/`, `views/`, `meta/`, `conflicts/`, and obsolete `refs/arks/keep/*`.
3. **Safe undo:** `arks undo` / `op restore` / `op revert` MUST verify commit object existence before moving Git refs (never writing dangling refs) and MUST delete branches/tags created after the restored operation.
   - **Named undo (#976):** `arks undo` MUST list each operation it reversed (`undone: <op> <description>`; `undone` with `--json`).
   - **External Git changes (#976):** an operation that records ref changes made with Git outside arks (`external git import`) MUST NOT be reversed by `arks undo` unless `--include-external` is passed; the refusal names the operation and changes nothing. Ref changes made by a Git-shaped verb under the `arks` personality (`arks commit`, `arks merge`, `arks reset`, ...) in a Kinetic repository are recorded as an operation of that verb (`arks <verb> (N ref change(s))`) when the verb succeeds, after changes that were already pending have been imported as external, so `arks commit` followed by `arks undo` needs no flag. Verbs run under the `git` personality stay external.
   - **Workspaces (#977):** `arks undo` restores the journal view only; it does not delete or recreate workspace directories. When an undone operation is `ws spawn` and the workspace still exists, or `ws remove` and it does not, `arks undo` MUST say so and name `arks ws remove <id>` / `arks ws spawn <id>` (`notes` with `--json`).
   - `swarm integrate` MUST describe its rollback as `arks undo` while the integrate is the latest operation.
   - **Working tree on restore (#975, #991):** `arks undo`, `arks redo`, `arks op restore` and `arks op revert` MUST write only the difference between what the working tree projects before and after the restore, where the projection is `HEAD` plus the difference of every lane applied in the worktree (`HEAD + sum(lane.head - lane.base)`) on each side. Paths outside that difference are not touched: uncommitted edits of other lanes, untracked files, and the applied content of a lane whose commits leave the branch but stay in the lane. Index entries the user staged (entries that differ from the old `HEAD` tree) MUST be carried over to the restored index. When a path inside the difference holds content that matches neither side, the restore MUST fail before any ref, index or file is changed and name the paths.

### 14.4 Worktree ↔ Workspace Unification (`BS-4`)

1. **Per-worktree workspace identity:** `default_workspace_id()` MUST derive a distinct workspace ID per `repo.git_dir()` (`default` for main worktree, `wt:<name>` for linked `git worktree` checkouts). `arks-config` MUST read `$GIT_COMMON_DIR/config` plus `$GIT_DIR/config.worktree` in linked worktrees, and `reftable` MUST isolate per-worktree `HEAD`.
2. **Git-native CoW/Physical workspaces:** `arks ws spawn --cow|--physical` and `arks sandbox fork --cow` MUST materialize workspaces outside `.git/` (or as standard linked Git worktrees under `.git/worktrees/arks-<id>` with a valid `.git` gitfile, `HEAD`, and `.git/index`), verifying blob OID equality before CoW-cloning from the main working tree so stock `git`, `arks`, IDEs, and search tools operate natively inside every workspace.

### 14.5 Modal Git Handoff & Conflict Lifecycle (`BS-7`)

1. **Fail-closed on active modal Git states:** When `.git/MERGE_HEAD`, `.git/rebase-merge/`, `.git/rebase-apply/`, `.git/CHERRY_PICK_HEAD`, `.git/REVERT_HEAD`, `.git/BISECT_START`, or unmerged index stages (`1`/`2`/`3`) exist, mutating Kinetic commands MUST fail closed with clear guidance rather than snapshotting conflict markers as clean commits. `arks conflict list` MUST surface both Kinetic conflicts and classic unmerged index entries. A rebase counts as in progress only while its state directory (`rebase-merge/` or `rebase-apply/`) exists, as in Git's `wt-status.c` (`wt_status_get_state`, <https://github.com/git/git/blob/master/wt-status.c>); a `REBASE_HEAD` pseudoref that Git left behind after a finished conflicted rebase MUST NOT block Kinetic commands (#1020).
   - **Sparse checkout (#981):** index entries that carry the skip-worktree bit (`CE_SKIP_WORKTREE`, index format v3 extended flags, <https://git-scm.com/docs/index-format>) mark paths a sparse checkout keeps out of the working tree (<https://git-scm.com/docs/git-sparse-checkout>). Lane operations that rewrite `.git/index` (`arks lane commit`, `lane apply`, `lane unapply`) MUST keep that bit on every entry that had it, MUST NOT write such a path into the working tree when it is absent, and `arks lane status` MUST NOT report an absent skip-worktree path as deleted or unassigned. Classic `arks stash` / `arks reset --hard` and `arks ws spawn` do not follow sparse patterns yet; that is tracked with #1013 and #981.
   - **Leftovers (#980):** a hook index file (`.git/arks-hook-index-<pid>-<n>`) whose owning process is gone MUST be removed by the next command that builds a hook index and by `arks kinetic gc-journal`; where process liveness cannot be decided, only files older than one day are removed. `arks undo` after the earlier operation was compacted MUST say that nothing is left to undo and name the compaction, not report a raw missing operation id. A commit made with an empty message plus the `Arks-Change-Id` trailer has that trailer as its subject, as stock Git does for `git commit --allow-empty-message -m "" --trailer` (measured on Git 2.55); the trailer is kept because change identity depends on it.
   - **Paths a lane cannot carry (#987):** lane manifests store repo-relative paths without a backslash, a colon or a control character (tab and newline included), so that a manifest reads the same on every host. A file on disk whose path breaks that rule and that no ignore rule covers MUST NOT be left out silently: `arks lane status` prints a warning that names the paths and reports them as `unsupported_paths` in `--json`, and `arks lane commit` carries the same warning in its output. Such files are neither owned nor unassigned; classic `arks add` / `arks commit` still track them.
2. **Complete conflict lifecycle:** Plain `arks push` MUST enforce `push_fence_check` (matching `arks push --onto`); `--allow-conflicts` MUST be restricted to `refs/arks/fabric/*`; `arks conflict resolve` MUST invoke `resolve_and_propagate`; working-copy snapshots and `amend` MUST preserve `conflict_manifest` whenever unresolved conflict markers remain.

### 14.6 Rich Git Constructs & Regulated-Repo Compliance (`BS-8`)

1. **Submodules, LFS, ignores, attributes, and multi-parent commits:** Kinetic snapshot, materialization, CoW, sandbox, and pack-building paths MUST preserve `160000` gitlinks verbatim (never recursing into submodules or looking up submodule OIDs in superproject ODB), attribute dirty gitlink bumps in `arks absorb` (folding into owning mutable commits and reporting immutable-base pins in `unattributed`), detect live submodule `HEAD` changes in read-only `split`/`fold` scans, write/clean `refs/arks/ws-keep/<ws_id>` keep-refs under `--submodules=share`, honor nested `.gitignore` / `!` negation / `.git/info/exclude` / `core.excludesFile`, respect `core.filemode`, `core.symlinks`, `core.autocrlf`, `.gitattributes` / LFS filters, `.git/shallow` boundaries, multi-parent merge ancestry, and reject duplicate tree entry names in `Tree::new`.
2. **Configurable `Arks-Change-Id` trailer (`arks.history.trailer`):** Supports `auto` (default: emit in Kinetic mode), `always`, and `never` (omit commit-message trailer for regulated repos with strict commit-msg/trailer allowlists; logical identity continues via `meta/`, `refs/notes/arks/meta`, and patch-ID matching).
3. **Configurable Git hooks & signing (`arks.hooks` & `commit.gpgsign`):** `arks.hooks = auto | enforce | off` (default `auto`: honors `pre-commit`, `commit-msg`, `pre-push`, and `core.hooksPath` on explicit commit/push boundaries); `commit.gpgsign` is honored when configured and rewrites explicitly handle/report `gpgsig`. **Re-staged hook content (#900):** when a `pre-commit` hook run by `arks lane commit` changes the staged content of a path the commit covers (a formatter followed by `git add` against the hook `GIT_INDEX_FILE`), the working-tree hunks of that path that did not exist before the hook ran are assigned to the committing lane and committed with it, as `git commit` commits re-staged content. Hunks that existed before the hook keep their owner. A new hunk that overlaps another applied lane's ownership fails the commit with an error naming the hook, the path, and that lane. **New file staged by the hook (#954):** a path that the hook adds to the hook index, that the index did not hold before the hook ran, and that exists in the working tree (a generated file followed by `git add`) is assigned to the committing lane as an owned file and committed with it, as `git commit` commits a file its hook added. When the lane cannot take the path, because another applied lane owns it or the lease fencing of the commit refuses it, the commit fails before it writes a commit and the message names the path. Other paths the hook stages outside the commit's own path set (an already tracked file the commit does not cover) are not adopted. Hook processes receive `GIT_DIR`, `GIT_WORK_TREE`, and `GIT_INDEX_FILE` without the Windows verbatim `\\?\` prefix so stock Git accepts them. **Alternate index (#928):** `arks` itself reads and writes the file named by `GIT_INDEX_FILE` in place of `$GIT_DIR/index` (git(1), `GIT_INDEX_FILE`: <https://git-scm.com/docs/git#Documentation/git.txt-GITINDEXFILE>), so a hook that stages with `arks add` changes the hook index and not the checkout's index. `index.lock` is taken beside the file in use. A relative value is resolved against the work tree root.
4. **Universal read-only `--at-op`:** `--at-op <op>` MUST fail closed on all mutating commands and apply uniformly to `log`, `diff`, `status`, `show`, `revset`, `sl`, and `conflict list|inspect`.
5. **Portable Git/GitHub history preservation (`arks.history.*`):** Governed by [[sot:root/arks-repository-layout-and-history-preservation]] (`refs/notes/arks/meta`, `notes.rewriteRef`, `arks history export|import|sync|status`, and PR `<!-- arks:meta {...} -->`).

### 14.7 Plain Stock Git Remotes & Server Mixed-Mode Coexistence (`BS-2`, `BS-3`, `BS-6`)

1. **Plain remote compatibility:** `arks clone --profile` MUST support HTTP/HTTPS/SSH remotes; `arks stack` & `arks sl --live` MUST resolve canonical `api.github.com` / `gitlab.com/api/v4` endpoints, support SSH remotes, paginate, use `--force-with-lease`, propagate push errors, fetch upstream trunk, and match squash-merged commits by `Arks-Change-Id`, `<!-- arks:meta -->`, or patch-ID; `arks push --onto` MUST probe capability, honor Git credential helpers, sync rebased remote tips into the local ODB, and fail clearly or fall back cleanly against plain Git servers; `trunk()` resolves `refs/remotes/origin/HEAD` before `main`/`master`.
2. **Server coexistence:** Governed jointly with [[sot:root/arks-self-host-server]] §38–§43 and [[sot:root/arks-repository-layout-and-history-preservation]] (atomic `arks-refs` CAS + `packed-refs.lock` delete, unified `RefUpdateGate`, OD-1 read-only bare repos, `--root` routing & `--basic-auth`/`arks ui` CSRF parity, `arks-hub fork()` single-root `arks/` secret/sidecar exclusion, `.arks/`↔`.github/` symmetry, SSH principal binding + >2 MiB window flow control, Webhook SSRF 3-way defense, atomic fail-closed `ForgeStore`/`HubStore`).

### 14.8 Cross-Mode Clean-Room Verification Gates (`G50–G54` — PASS)

| Gate | Matrix | Required Clean-Room Invariants (`git 2.39.5` pin) | Authoritative Receipt (`in_docker: true`) | Verdict |
|------|--------|---------------------------------------------------|-------------------------------------------|---------|
| **G50** | `M-1` Local Mixed (`git` ↔ `arks` interleaved) | Zero `HEAD`/index/inverse-delete split-brain; zero `reconcile` phantom commits; plain `arks push` conflict fence; `MERGE_HEAD`/stage 1–3 guard; submodule/LFS/`.gitignore`/hooks/`gpgsig`/`--at-op`/`worktree`↔`ws`/`git gc --prune=now` + `undo` + `refs/notes/arks/meta` (`git notes` & `git commit --amend` `notes.rewriteRef`) + `git fsck --full --strict` | `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json` · `report.md` | **PASS** |
| **G51** | `M-2` Bare `arks serve` & Non-Bare `arks ui` Mixed | Zero `refs/arks/*` wire leaks (`ls-remote` HTTP/SSH/daemon/dumb) & `receive-pack` write refusal; `git gc` + `packed-refs` delete (zero resurrection); 16×16 classic `git push` vs `push --onto`/Headless API concurrency via `RefUpdateGate`; bare OD-1 read-only; `--root` `/graph` + API + `--basic-auth` + `.arks/`↔`.github/` symmetry + `arks-hub fork` zero secret leak; non-bare `arks ui` safety | `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json` · `report.md` | **PASS** |
| **G52** | `M-3` Plain Stock Git Remotes (`git-http-backend` / OpenSSH / GitHub-GitLab shapes) | `clone --profile` over HTTP/SSH; `push --mirror` zero `refs/arks/*` leak; `push --onto` probe/fallback; real-shaped GitHub/GitLab `stack submit/sync/status` (incl. `<!-- arks:meta -->`), `sl --live`, and fresh `git clone` + `arks history sync` round-trip reconstruction | `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json` · `report.md` | **PASS** |
| **G53** | `M-4` Mixed-Team Round-Trip (Stock `git` A ↔ Kinetic B) | Stacked PR submit → A squash-merge & review commit → B `stack sync` (`Arks-Change-Id` + `refs/notes/arks/meta` + patch-ID) without losing A's commit; A merge/signed/submodule/tag/delete → B Kinetic pull/ops; `arks.history.trailer=never` regulated-repo workflow | `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json` · `report.md` | **PASS** |
| **G54** | `M-5` Lossless Round-Trip (`Git → Kinetic → Git → Kinetic`) | `git init` → `arks kinetic enable` (`.git/arks/kinetic/`, `refs/arks/keep/`) → stacks/workspaces/conflict resolve → `arks kinetic disable --branch ... --purge` → pure stock `git 2.39.5` `status`/`log`/`fsck --full --strict`/`gc --prune=now`/`push --mirror`/commits (0 internal refs, 0 sidecars, 0 lost commits) → re-`enable` lossless re-import | `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json` · `report.md` | **PASS** |

---

## 15. Ongoing R&D Completeness & Integrity Verification (`G55–G60`)

Exhaustive Kinetic engine completeness and adversarial integrity verification (`G55` crash durability & pin/epoch-safe GC, `G56` `DirstateV2` racy-git & special entries, `G57` `K-Merge` rename/copy & 10k algebraic property fuzzing, `G58` `K-DAG` & `arks-revset` differential fuzzing & 100k scale, `G59` full 19-opcode POSIX FUSE v7 & dynamic OS watchers, `G60` long-horizon mixed state-machine chaos oracle + Docker clean-room certification) is governed by [[sot:root/arks-v2-kinetic-completeness-and-integrity-verification]] and [[plan:root/20261130143000]], and now passes **6/6** inside Docker clean-room (`arks-verify-m1:0.1.0` `git 2.39.5` + `arks-stress:latest` `--memory=1g --cpus=2`; receipt `.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json`, `190/190` tests PASS, `0` `v1.x` regressions, `0/140` live OSV CVEs; `/dev/fuse` kernel mount honestly host-gated `false`). `v2.0` remains non-release R&D (`Cargo.toml` frozen at `1.3.0`) pending explicit Level A2 owner release decision.

---

## 16. Serve infrastructure amendments (`K-a`–`K-h`, `v2.0` only)

Kinetic-specific rows of the `arks serve` infra baseline. Shared rules live in
[[sot:root/rest-api-standards]], [[sot:root/serve-operations]], and
[[sot:root/identity-and-access]]; these rows add the Kinetic deltas only. Statuses are honest;
none of these rows is covered by the `G40`–`G60` receipts above.

| ID | Requirement | Status |
|---|---|---|
| K-a | `refs/arks/fabric/*` GC: once the owning stack is closed or merged and a TTL (`arks.fabric.retain`) has elapsed, the job runner prunes the fabric ref; `arks kinetic fabric gc --dry-run` lists candidates without deleting. Active leases and refs reachable from open stacks are never pruned. (`refs/arks/keep/*` pruning stays with `gc-journal`, §14.3.) | Missing |
| K-b | Lease fencing: every lease carries a monotonically increasing `lease_epoch: u64`; writes present the epoch and a stale epoch is rejected with 409 problem+json. Single-node only; multi-node fencing is a non-goal. | Missing |
| K-c | `GET /api/v1/kinetic/events` Server-Sent Events (`id`, `event`, `data`; `Last-Event-ID` resume); `GET /api/v1/kinetic/badges` polling stays as fallback. | Partial (polling only) |
| K-d | Kinetic API errors use RFC 9457 problem+json; `ok:false` is sent alongside during the transition window, and its removal is recorded here. | Partial (`{"ok":false,"error"}` dialect) |
| K-e | Kinetic list endpoints (graph, fabric, attestations) paginate with an opaque `cursor` and `Link rel="next"`. | Missing (full lists) |
| K-f | Multi-repo Kinetic route alias. | Implemented |
| K-g | Kinetic routes are registered in the shared API route table with `line = V2Only`, so the generated OpenAPI document covers them and the `v1.0` document has none. | Partial (hand-written paths) |
| K-h | PAT/OAuth scope `kinetic:write` gates mutating Kinetic routes; Kinetic mutations write `kinetic.*` audit events. | Missing |

Each `v2.0`-only pull request implementing a row carries a `Port-Waiver:` naming this section.
