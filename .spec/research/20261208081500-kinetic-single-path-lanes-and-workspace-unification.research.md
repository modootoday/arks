---
id: research:root/20261208081500
title: Kinetic single-path multi-tasking, virtual lanes, and worktree/bookmark unification
status: active
created: 2026-12-08T08:15:00Z
updated: 2026-12-08T08:15:00Z
tags: [research, kinetic, virtual-lanes, workspace, worktree, bookmark, gitbutler, jujutsu, projfs, agent-skills]
rel:
  depends_on:
    - sot:root/arks-lease
    - sot:root/lease-concurrency-intent
    - sot:root/multi-agent-git-concurrency-scenarios
    - sot:root/arks-built-in-agentic-skills
    - sot:root/public-surface
    - research:root/20261202120000
---

# Kinetic single-path multi-tasking, virtual lanes, and worktree/bookmark unification

Survey date: **2026-12-08 UTC**. Codebase baseline surveyed: `origin/v2.0` (`b3b0cd40`) and `origin/main` (`a6e57a4b`). Related `origin/main` multi-session contention analysis: `research:root/20261201203000`.
Scope: architectural gap audit of `arks` Kinetic `v2.0` multi-tasking in a single physical directory, primary-source comparative survey of virtual branches, megamerge workflows, and virtual working trees, a 3-layer hybrid roadmap, and the required co-evolution plan for `arks` built-in Agent Skills and multi-ecosystem plugin manifests.
**Honesty note:** This note is a technical survey and architectural recommendation; it makes no product Claimed assertion.

## 1. Problem Statement & `v2.0` Ground-Truth Gap Audit

Although `arks` Kinetic `v2.0` implements multi-workspace storage primitives (`RepoView.workspaces: BTreeMap<String, WorkspaceView>` in `crates/arks-kinetic/src/journal/mod.rs` and `arks workspace spawn --in-memory|--cow|--vfs|--physical` in `crates/arks/src/cmd/kinetic/ws.rs`), developers and AI coding agents operating inside one local checkout still hit a practical bottleneck: **a single working directory effectively supports only one active task at a time.**

Inspection of `origin/v2.0` identifies four concrete structural gaps behind this friction:

| Gap ID | Codebase Observation (`origin/v2.0`) | Practical Developer / Agent Symptom |
|---|---|---|
| **G1: Single `@` (`WorkspaceView`) per physical checkout** | `crates/arks/src/cmd/kinetic/colocated.rs` and `draft.rs` bind one physical working tree (`@`) to one `WorkspaceView` OID; there is no file/diff-hunk lane registry (`lanes/*.json`) or synthetic composite checkout. | Concurrent edits for Task A and Task B inside the same directory tangle into one diff; separating them requires manual `split`/`absorb` or copying files into a second folder. |
| **G2: Split `worktree` vs `ws` & missing first-class `bookmark` CLI** | `crates/arks/src/cmd/worktree.rs` does not register new linked worktrees into `K-Journal` (`RepoView.workspaces`), while Kinetic lacks a dedicated `arks bookmark` command tracking `refs/heads/*` across `amend`/`rebase`/`stack sync`. | Linked worktrees created via standard `arks worktree add` sit outside Kinetic `sl` visibility unless `arks ws spawn --colocate` is used, and branch-free revisions feel disorienting vs Git branches. |
| **G3: Tier 1A (`--in-memory`) tool opacity** | `InMemoryWorkspace` (`crates/arks-kinetic/src/mem_ws.rs`) overlays blobs in memory and is reachable only via `arks ws exec --read|--write|--diff|--commit`. | IDEs, LSPs, `cargo`, `tsc`, and test runners cannot read or build an `--in-memory` workspace directly on disk. |
| **G4: Tier 1B (`--cow`) cache cost & Tier 2 (`--vfs`) Windows gap** | `arks ws spawn --cow --profile` (`crates/arks-kinetic/src/cow_ws.rs`) creates separate physical directories; `arks-vfs` targets Linux `/dev/fuse` and loopback NFSv3 without a Windows Projected File System (ProjFS) provider. | Spawning a second physical directory triggers full `target/` or `node_modules/` rebuilds and IDE context switches; Windows lacks zero-copy virtual tree hydration. |

## 2. Primary-Source Industry Survey (2025–2026)

Three production VCS architectures address concurrent multi-tasking without traditional `git stash` / `git checkout` thrashing:

1. **GitButler Virtual Branches & Single-Directory Hunk Lanes**
   - Primary source: [GitButler Documentation](https://docs.gitbutler.com/) (Virtual Branches, Hunk Ownership, `but` CLI).
   - Mechanism: Keeps one physical working tree anchored on a synthetic integration state (`gitbutler/workspace`) representing the union of all applied virtual branches. Ongoing `git diff` hunks are assigned to discrete virtual branch lanes; committing a lane extracts only its owned hunks onto that lane's isolated commit chain while keeping standard `.git` interchange intact.
   - Trade-off: Zero disk duplication and shared IDE/build-server state, at the cost of hunk-overlap coordination when two tasks touch identical lines or break compilation for each other.

2. **Jujutsu (`jj`) Megamerge, `absorb`, Bookmarks & Workspaces**
   - Primary sources: [Jujutsu Documentation — Bookmarks](https://jj-vcs.github.io/jj/latest/bookmarks/) and [Jujutsu — Working Copy & Workspaces](https://jj-vcs.github.io/jj/latest/working-copy/).
   - Mechanism: Treats a multi-parent commit (`megamerge`) as an ordinary working copy `@` combining multiple parallel feature lines; edits made in the unified directory are routed back to owning ancestors via `jj absorb` or `jj squash --into`. Named `bookmarks` automatically follow rewritten commits across `amend`/`rebase`, while `jj workspace add` creates shared-store physical directories when compiler isolation is required.
   - Trade-off: Fits `arks`'s existing `arks compose`, `arks absorb`, `ChangeUid`, and `K-Journal` primitives directly; however, newly created files or brand-new functions lack ancestor blame history for automatic `absorb` and need explicit lane binding.

3. **Sapling (`sl`) + EdenFS / Windows Projected File System (ProjFS)**
   - Primary sources: [Sapling SCM Documentation](https://sapling-scm.com/docs/overview/getting-started/) and [Microsoft Windows Projected File System (ProjFS)](https://learn.microsoft.com/en-us/windows/win32/projfs/projected-file-system).
   - Mechanism: Projects massive repositories lazily through OS filesystem virtualization (FUSE on Linux, NFS on macOS, ProjFS on Windows), hydrating only read/modified files on demand while sharing a single backing store.
   - Trade-off: Near-instant physical workspace creation at monorepo scale, yet still presents distinct directory paths per checkout and requires OS-level virtualization setup (e.g., Windows ProjFS optional feature).

4. **Stock Git Linked Worktrees (Interchange Baseline)**
   - Primary source: [git-worktree(1)](https://git-scm.com/docs/git-worktree).
   - Mechanism: Creates separate working directories with independent `HEAD` and `.git/index` backed by `.git/worktrees/<name>` sharing `.git/objects` and non-per-worktree refs.
   - Trade-off: Bulletproof compiler/test isolation and universal tool compatibility, but duplicates build artifacts (`target/`, `node_modules/`) unless caches are shared.

### Comparative Matrix

| Dimension | A. Virtual Lanes (GitButler style) | B. Mega-Merge + Bookmarks (`jj` style) | C. OS VFS / CoW (`Sapling`/EdenFS/ProjFS) | Stock `git worktree` |
|---|---|---|---|---|
| **Same physical path (`pwd`)** | Yes (native) | Yes (via `megamerge`) | No (distinct mount/dir) | No (distinct dir) |
| **Shared `target/` & IDE/LSP** | Yes (100% shared) | Yes (100% shared) | Optional cache mount | Requires external cache env/junction |
| **Parallel conflicting compiles** | No (shared build tree) | No (shared build tree) | Yes (isolated FS) | Yes (isolated FS) |
| **Handles brand-new files cleanly** | Yes (explicit lane ownership) | Manual without ancestor hunk | Yes | Yes |
| **Reuse of `arks` v2 primitives** | High (`compose` + `lease` + `absorb`) | Very High (`compose` + `absorb` + `K-Journal`) | Medium (`arks-vfs` + `cow_ws`) | Existing (`worktree.rs`) |

## 3. Recommended Architecture: 3-Layer Hybrid Roadmap

Rather than adopting a single paradigm in isolation or compromising `.git` purity, `arks` should combine **Virtual Lanes (A)** with **Mega-Merge/Bookmarks (B)** and **Cache-Shared CoW/VFS (C)** across three incremental layers. Standard `.git` remains the sole object store (`git fsck --full --strict` clean; CELIR remains excluded per ADR `20261119200000`).

### Layer 1 (P0 · New Feature): Kinetic Virtual Lanes (`arks lane`) — Single-Path Multi-Tasking

Enable multiple independent feature/fix lanes inside **one physical checkout** without `checkout` switching or separate folders:

- **CLI surface**:
  - `arks lane create <name> [--from <rev>] [--intent <summary>]`
  - `arks lane list [--json]` / `arks lane status [--json]`
  - `arks lane apply <name>` / `arks lane unapply <name>`
  - `arks lane assign <path-or-hunk-spec> --lane <name>` (with `--all-unassigned` helper)
  - `arks lane commit <name> -m <msg>` / `arks lane absorb` / `arks lane push <name>`
- **Synthetic composite working tree**:
  - Track applied lanes and per-file/per-hunk ownership manifests under `.git/arks/kinetic/lanes/<lane>.json` (protected by `K-Journal` atomic ops and `arks undo`).
  - Use `arks`'s algebraic `compose` logic (`crates/arks-kinetic/src/compose` / `ast_merge.rs`) to project the union of applied lanes onto the single physical working tree.
  - Integrate with `arks lease acquire --lane <name>` and `ARKS_LANE=<name>` environment context so new untracked files and newly edited hunks created by a session automatically bind to that lane without colliding with sibling sessions in the same directory.
- **Conflict & safety semantics**:
  - Disjoint files/hunks across lanes apply cleanly and commit independently onto each lane's base commit.
  - Overlapping edits to the same hunk fail closed during `lane commit` (or materialize structured conflict manifests via `arks conflict`) and remain 100% reversible via `arks undo --preview`.

### Layer 2 (P1 · UX Unification): First-Class `arks bookmark` & Unified `worktree` ↔ `ws`

Eliminate the conceptual split between Git branches/worktrees and Kinetic workspaces:

- **`arks bookmark` (`create|move|rename|delete|track|list`)**:
  - Provides explicit named pointers that automatically advance with `ChangeUid` evolution across `arks amend`, `arks absorb`, `arks split`, `arks fold`, and `arks stack sync`, mirroring bidirectionally to standard `refs/heads/<name>` so `git`/`gh`/CI tooling sees ordinary branches at all times.
- **Unified `worktree` ↔ `ws` registration**:
  - Wire `crates/arks/src/cmd/worktree.rs` (`arks worktree add|remove|prune`) to invoke the same `WorkspaceRecord` + `K-Journal` `WorkspaceView` registration path as `arks ws spawn --colocate`.
  - Surface all physical worktrees, CoW workspaces, and single-path virtual lanes uniformly in `arks sl` and `arks ui`.

### Layer 3 (P2 · Physical Isolation Acceleration): `--share-cache` CoW & Windows ProjFS

When two tasks truly require isolated filesystems (e.g., incompatible `Cargo.toml` lockfile experiments or simultaneous `cargo test` builds):

- Add `--share-cache` (opt-in shared `target/` or package cache mapping) to `arks ws spawn --cow --profile <name>` so isolated CoW directories avoid cold rebuilds.
- Evaluate an opt-in Windows Projected File System (`ProjFS`) backend in `crates/arks-vfs` (alongside existing Linux `/dev/fuse` and macOS NFSv3 codecs) behind `--features vfs`.

## 4. Mandatory Co-Evolution: Agentic Skills & Multi-Ecosystem Plugin Sync

Per [[sot:root/arks-built-in-agentic-skills]], shipping Layer 1 (`arks lane`) and Layer 2 (`arks bookmark` + unified `worktree`/`ws`) is incomplete until AI coding agents are taught how to use single-path virtual lanes alongside isolated workspaces. Every implementation milestone MUST synchronously update the full single-source plugin surface:

| Surface | Required Update When Layer 1 / Layer 2 Ships |
|---|---|
| **Canonical Skills (`skills/`)** | Update `parallel-lane` (choose `arks lane` for disjoint same-folder tasks vs `arks ws --cow` for isolated builds), `stacked-pr` (`arks bookmark` & `arks lane commit` stack flow), `kinetic-flow` (`arks lane`, `arks bookmark`), and `kinetic-workspaces` (`--share-cache`, unified `worktree`↔`ws` + `lane`). Evaluate adding a dedicated `kinetic-lanes` skill or consolidating within the 8-skill catalog. |
| **Plugin Manifests & Governance** | Update `rules/AGENTS.md` (Priority 0 routing for `arks lane` / `arks bookmark`), `agents/arks-kinetic-operator.md`, `plugin.json` (`suggestedPrompts` + version bump, e.g. `2.2.0`), `.claude-plugin/{plugin,marketplace}.json`, and `gemini-extension.json`. |
| **Rust Binary & Docs** | Update `crates/arks-agent/src/skills.rs` (`BUILTIN_SKILLS`, YAML 1.2 + 7-manifest tests), `docs/agent-skills.md`, `docs/kinetic-workspaces.md`, and run `claude plugin validate --strict .` + `agy plugin validate --strict` + `gemini extensions validate`. |

## 5. Next Steps (Spec-First Promotion Criteria)

1. Promote **Layer 1 (`arks lane`)** and **Layer 2 (`arks bookmark` & `worktree`↔`ws` unification)** into a dedicated normative SoT (`.spec/sot/arks-kinetic-virtual-lanes.sot.md`), ADR, and phased delivery plan on `main` / `v2.0` before writing Rust implementation code.
2. Specify deterministic hunk-ownership persistence, `ARKS_LANE` session auto-attribution, `arks undo` invariants, and Docker clean-room interop tests (`git fsck --full --strict` + concurrent lane commit matrix).
3. Schedule **Wave N (Skills & Plugin Sync)** as the final required exit phase of the delivery plan so `modootoday/arks` ships updated `SKILL.md` bytes and `plugin.json` / `.claude-plugin/` / `gemini-extension.json` together with the feature.
