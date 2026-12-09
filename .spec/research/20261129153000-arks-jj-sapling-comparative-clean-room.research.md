---
id: research:root/20261129153000
title: Clean-room comparative research — arks vs Jujutsu (jj) vs Meta Sapling SCM and next-generation VCS design opportunities
status: active
created: 2026-11-29T15:30:00Z
updated: 2026-11-29T15:30:00Z
tags: [research, clean-room, comparative, jj, jujutsu, sapling, v2, kinetic, licensing, strategy, multi-agent]
verify: manual
rel:
  depends_on:
    - sot:root/product-intent
    - sot:root/crate-architecture
    - sot:root/lease-concurrency-intent
    - sot:root/arks-self-host-server
    - sot:root/arks-cli-personality-factory
    - sot:root/arks-agent-product-intent
    - sot:root/multi-agent-git-concurrency-scenarios
    - sot:root/storage-celir-boundary
    - adr:root/20261108083507
    - adr:root/20261119200000
---

# Clean-room comparative research: arks vs Jujutsu (`jj`) vs Meta Sapling SCM

Classification: **survey + options + architectural recommendation** (`design-input only`; does **not** invent Claimed or Verified status for any proposed `v2.0` capability).

## 1. Clean-room provenance & IP boundary charter

This research operates under a strict **Two-Room Conceptual Clean-Room Protocol**:

1. **Permitted inputs (Room A — this document):**
   - Public user documentation, conceptual architecture overviews, release changelogs, engineering blog posts, and license metadata for Jujutsu (`docs.jj-vcs.dev`, Apache-2.0) and Meta Sapling (`sapling-scm.com/docs`, `engineering.fb.com`, GPL-2.0 core / MIT ISL).
   - Standard computer-science foundations (signed-multiset conflict algebra, CRDT join semilattices, MVCC operation logs, topological interval DAG indexing, OS-native copy-on-write / FUSE3 / ProjFS / FileProvider interfaces) and public Git primary documentation.
   - The `arks` repository's own Specfold canon and codebase (`Apache-2.0 OR MIT`).
2. **Forbidden inputs (zero contamination):**
   - Zero source-code inspection, cloning, vendoring, line-by-line translation, or structural transcription from `jj-vcs/jj` or `meta/sapling` (`facebook/sapling`).
   - Zero GPL-2.0 transitive dependencies in `arks` (would destroy `arks`'s permissive `Apache-2.0 OR MIT` dual license).
   - Zero `gix` / gitoxide dependencies (forbidden end-state per [[adr:root/20261108083507]]).
   - Zero CELIR dependencies (withdrawn per [[adr:root/20261119200000]]).

### License risk matrix

| System | Primary License | Ecosystem / Embedding Risk | Clean-Room Implication for `arks` |
|--------|-----------------|----------------------------|-----------------------------------|
| **`arks` (v1.2.0 GA)** | **Apache-2.0 OR MIT** | Maximum permissive compatibility for commercial, enterprise, Rust ecosystem, and dual-licensed crates | Baseline invariant: all `v2.0` crates, protocols, and embedded UI MUST remain `Apache-2.0 OR MIT` |
| **`jj` (Jujutsu, v0.47.x)** | **Apache-2.0** | Permissive, but lacks MIT dual-license leg; relies on `gix` (MSRV churn, transitive crate risks) and retains copyright attribution requirements | Zero code reuse; derive only mathematical concepts (algebraic merges, operation-log views, revset algebra) independently |
| **`sapling` (Meta SCM)** | **GPL-2.0** (CLI `sl`, Mononoke, EdenFS); **MIT** (ISL web UI & docs) | **Viral copyleft hazard:** copying or translating any `sl`/EdenFS/Mononoke code legally contaminates permissive Rust binaries | Absolute clean-room wall; derive only conceptual UX patterns (smartlog elision, hunk absorption, lazy VFS/DAG principles) from first principles |

---

## 2. Executive comparison: purpose, philosophy, and architecture

### 2.1 Core purpose & origin philosophy

- **`arks` (v1.2.0 GA — Native Rust Git Engine + Self-Hosted Forge + Multi-Session Leases):**
  - *Purpose:* Eliminate stock Git's exclusive lock contention under tens to hundreds of concurrent sessions (AI agents, CI orchestrators, developers) while offering **100% drop-in Git CLI, `.git` on-disk, `git-daemon`, and `gh` compatibility** plus an all-in-one single-binary self-hosted forge (`arks serve`), without ever spawning `git` or `gh`.
  - *Philosophy:* Standards compatibility first; performance second; zero retraining (`alias git=arks`); single static Rust binary owns both client and server ends of the wire.
- **`jj` (Jujutsu, v0.47.x — Next-Gen Git-Compatible VCS Frontend):**
  - *Purpose:* Redesign version-control user mental models and repository semantics from first principles (synthesizing ideas from Google Piper/CitC, Mercurial, Darcs, and Git) to make day-to-day history shaping simple, fearless, and concurrency-safe while interoperating with Git repos.
  - *Philosophy:* Minimal orthogonal primitives (working copy = commit; conflicts = first-class data; every op = immutable view snapshot; backend-abstracted storage).
- **`sapling` (Meta Sapling SCM — Extreme-Scale Monorepo Stacked-Diff SCM):**
  - *Purpose:* Scale developer workflows to repositories with **tens of millions of files and commits** so every operation is `O(working set)` rather than `O(repository size)`, paired with Meta's opinionated stacked-diff review ergonomics.
  - *Philosophy:* One command per action; anonymous commit stacks visualized by Smartlog/ISL; lazy virtualization (EdenFS + Mononoke + Segmented Changelog + Commit Cloud) eliminating local full-repo assumptions.

### 2.2 Eighteen-dimension comparative matrix

| Dimension | `arks` (v1.2.0 GA) | `jj` (Jujutsu v0.47.x) | `sapling` (Meta SCM OSS) |
|-----------|--------------------|------------------------|--------------------------|
| **1. Primary License** | **Apache-2.0 OR MIT** | Apache-2.0 | **GPL-2.0** (core/server/VFS), MIT (ISL UI) |
| **2. Implementation Stack** | Single static Rust binary (zero `git`/`gh`/`gix`) | Rust binary (`jj-lib` + `jj-cli`, uses `gix` + external `git` for remote/worktree edges) | Polyglot: Rust + Python + C++ + Node/TypeScript (ISL) |
| **3. Drop-In `git` CLI Parity** | **Verified 185/185 cmds**, 1,852/1,852 options, `alias git=arks` | **None** (brand-new CLI grammar) | **None** (Mercurial-derived `sl` CLI grammar) |
| **4. `.git` On-Disk Fidelity** | **100% native `.git`** (`git fsck` clean always) | Colocated `.jj/` + `.git/` (auto import/export; detached HEAD; `.jjconflict-*` dummy trees) | Split-brain: `.git` mode (loses scalability, shells out to `git checkout` on `goto`) vs `.sl` mode (breaks `git` CLI) |
| **5. Git Ecosystem Features (Submodules / LFS / Hooks / `.gitattributes` / Signing)** | **All Verified** (native LFS client+server, submodules, hooks, SSH/OpenPGP/X.509 signing, reftable, partial clone) | **Major gaps:** no submodules, no LFS, no `.gitattributes`, no hooks, no partial clone, incomplete annotated tags; signing supported | **Partial/Broken in OSS:** LFS read-only in `.git` mode / none in `.sl`; incomplete submodules; ignores `.gitattributes` on commit/diff; no local tags; no Git hooks |
| **6. Working-Copy Model** | Classic Git staging area (`index`) + `stash` (modal dirty checks) | **Working-copy-as-a-commit** (auto-snapshot on every cmd; no index/stash) | Explicit commit without staging area (`sl commit`/`amend -i`, `sl shelve` still needed) |
| **7. Conflict Handling** | **Modal & blocking** (textual conflict markers halt rebase/merge) | **First-class algebraic conflicts** (`A+(C-B)` tree expressions; non-blocking, rebasable, auto-propagating) | **Modal & blocking** (must resolve before commit/restack; ISL blocks drag-drop rebase when dirty) |
| **8. Change Identity & Evolution** | None (SHA-1/SHA-256 commit OID mutates on rewrite) | **Stable `ChangeId`** + auto-descendant rebase + `evolog` + `jj converge` | **Commit mutation history** + auto-restack (`sl restack`, `sl obslog`) |
| **9. Undo & Time Travel** | Git `reflog` (ref tips only; cannot undo working tree or multi-ref ops atomically) | **Immutable Operation Log (`op log`)** (repo-wide atomic undo, revert arbitrary op, `--at-op` time travel) | **MetaLog + Visual `sl undo -i`** (interactive graph preview; split between `undo` and `uncommit`/`unamend`) |
| **10. Query & Graph UX** | Standard `git log` / `rev-list` (noisy defaults) | **Revsets + Filesets + Templates** + concise default graph + Megamerge workflow | **Smartlog (`sl`) + Super Smartlog (`sl ssl` live CI/PR)** + Revsets + `absorb`/`split`/`fold` |
| **11. Local Concurrency Model** | **Pessimistic leases (`arks-lease`)** + ordered ref-shard batch apply + M26 shared-index N-way | **Optimistic lock-free MVCC** via Operation Log (even safe on synced/distributed FS; can produce divergent changes) | Single-user local lockfile (built for one human per devserver) |
| **12. Monorepo Scale (`O(working set)`)** | Sparse-checkout + partial clone + reftable + fast Rust `xdiff`, but monolithic `.git/index` & full checkout copies | Physical working copy + Watchman optional; slow import/export with many refs; no `.jj/` GC yet | **World-class in Meta internal** (EdenFS + Segmented Changelog + lazy fetch + Watchman); **largely unavailable/unsupported in OSS** |
| **13. Visual Interactive Graph GUI** | SSR Forge Web UI (GitHub-style code/PR browser; no local drag-and-drop DAG editor) | None built-in (relies on 3rd-party GUIs/TUIs) | **Interactive Smartlog (`sl web` / VS Code ISL)** — drag-and-drop rebase, live PR badges |
| **14. Stacked PR / Forge Integration** | Flat `gh` client (`171/171` v1 cmds) + `arks serve` PRs (1 branch = 1 PR; no native stack submit) | None built-in (`jj git push --change` requires manual base-branch management in forge UI) | Built-in `sl pr submit --stack` + ReviewStack (**GitHub-only** outside Meta) |
| **15. Self-Hosted Server / Forge** | **Production-ready single-binary `arks serve`** (Smart HTTP, SSH, TLS, REST API, SSR Web UI, RBAC, 2FA, LFS, Actions, CVE-0) | **None** | **Mononoke** (GPL-2.0, Meta-internal Bonsai server; explicitly unsupported for public OSS deployment) |
| **16. Cloud Backup & Push-Rebase** | Manual `push` only (unpushed local work lost on crash); client-side rebase races | None in OSS (Google Piper/CitC internal only) | **Commit Cloud + Server-side `push --to`** (Meta Mononoke only; unavailable for GitHub/OSS) |
| **17. Multi-Agent Swarm Readiness** | Strongest lock/lease safety & `git` drop-in, `/agents` dashboard, `arks agent` review/CEV; lacks virtual zero-copy workspaces, non-blocking conflicts, speculative sandboxes, and headless commit API | Great undo & non-blocking conflicts for 1–5 agents; breaks agents expecting `git` CLI; lacks leases (divergence storms at N=50+); lacks server/sandbox APIs | Weak for swarms: heavy polyglot stack, blocking conflicts, no agent leases, no self-hosted server for OSS |
| **18. Distribution Footprint** | 8 universal native targets across Releases, Homebrew, Scoop, Nix, crates.io, PyPI, npm, RubyGems, Docker | Cargo / prebuilt single binary (high MSRV `1.97.1`) | Heavy build (Rust + Python + CMake + OpenSSL + Node/Yarn); limited OSS packaging |

---

## 3. Deep-dive analysis: strengths, weaknesses, targets, and differentiators

### 3.1 `arks` (v1.2.0 GA)

- **Core Differentiators:**
  1. Only pure-Rust, zero-`git`-spawn, zero-`gix`, `Apache-2.0 OR MIT` engine delivering verified 1:1 `git` + `gh` + `git-daemon` drop-in parity.
  2. Only VCS in this comparison that ships a **production-hardened, single-binary self-hosted forge (`arks serve`)** with Smart HTTP, SSH, TLS, LFS, RBAC, 2FA, and SSR Web UI out of the box.
  3. Only VCS with clean-room verified **multi-session lease coordination (`arks-lease`)** and shared-index N-way safety on standard `.git` repos.
- **Unvarnished Structural Weaknesses (What `arks v2.0` MUST Overcome):**
  1. **The Git 2005 Mental-Model Trap:** By perfecting Git parity, `arks v1` inherited Git's modal staging area, blocking textual merge conflicts, `stash` fragility, lack of stable Change IDs across rebases, noisy `log`, and lack of repo-wide atomic `undo`.
  2. **Pessimistic-Only Concurrency Ceiling:** Leases prevent write collisions on disjoint ref shards and serialize shared-index writes cleanly, but `arks v1` lacks lock-free MVCC operation-log convergence, safe multi-host sync semantics, and repo-wide rollback of failed multi-agent waves.
  3. **Physical Checkout & `O(repo)` Scaling Bottleneck:** Parallel agents still require heavy physical `worktree` directories (duplicating working files on disk) and monolithic `.git/index` scans; `arks v1` has no zero-copy virtual workspace, no headless in-memory agent workspace, no segmented lazy commit-graph index, and no embedded FS-watcher.
  4. **Missing Stacked-Diff & Visual DAG Ergonomics:** No Smartlog/Super-Smartlog, no `absorb`/`split`/`fold`/auto-restack, no native stacked-PR lifecycle, and no interactive drag-and-drop DAG editor (`arks ui`).
  5. **No Background Durability or Server-Side Push-Rebase:** Unpushed local commits and agent working trees are lost if an ephemeral container or laptop dies; N concurrent agents pushing to `main` still hit non-fast-forward rejection storms.
  6. **Shallow Agent-Native Semantics:** `arks agent` is a review/CEV bot CLI, not an agent-native revision substrate with speculative sandboxes, cryptographic verification attestations, or headless server-side commit APIs.
- **Current Target Consumers:** Multi-agent orchestrator engineers, CI/CD & cloud-sandbox platforms needing drop-in `git`/`gh` replacement, security-conscious enterprises wanting a zero-dependency self-hosted forge, and Rust/systems developers wanting faster Git without changing habits.

### 3.2 `jj` (Jujutsu, v0.47.x)

- **Core Differentiators:**
  1. Cleanest conceptual VCS data model in modern history: working-copy-as-commit + first-class algebraic conflicts + stable Change IDs + immutable CRDT Operation Log.
  2. Fearless history editing and universal time-travel undo (`jj undo`, `jj op restore`, `--at-op`).
  3. Plug-in backend abstraction proven both locally (Git backend) and at planetary scale (Google internal Piper/CitC backend).
- **Structural Weaknesses:**
  1. **Ecosystem & Feature Deficit:** Missing submodules, LFS, partial clones, `.gitattributes`, and Git hooks block adoption across game dev, ML/data, enterprise polyrepos, and strict pre-commit organizations.
  2. **Leaky Colocation Abstraction:** `.jjconflict-*` trees, detached HEAD, import/export latency on high-ref repos, and interleaving races with IDE background `git` commands create ongoing friction.
  3. **Zero Drop-In Compatibility & Zero Server/Forge Story:** Breaks every script, IDE, and LLM trained on `git`; provides no server, no Commit Cloud, no visual graph UI, and no first-class stacked-PR forge integration.
  4. **Auto-Snapshot Footguns & Unbounded Internal Metadata:** Accidental snapshotting of untracked build outputs/secrets; build-system hash thrash; no garbage collection for `.jj/` operation/stacked tables; uncoordinated multi-agent edits explode into manual divergence cleanup.
- **Current Target Consumers:** Power-user individual developers, Rust/systems/OSS contributors, trunk-based & Gerrit/stacked-patch enthusiasts, Google engineers, and small AI-agent workflows (1–5 local agents) prioritizing cheap undo.

### 3.3 `sapling` (Meta Sapling SCM)

- **Core Differentiators:**
  1. Proven `O(working set)` monorepo architecture (EdenFS + Segmented Changelog + lazy tree/file/commit fetching + Watchman).
  2. Best-in-class stacked-diff ergonomics: Smartlog/Super-Smartlog, Interactive Smartlog (ISL) web & VS Code UI, `absorb`/`split`/`fold`, visual `undo -i`, and `sl pr submit --stack`.
  3. Commit Cloud + server-side push-rebase (`push --to`) eliminating lost local work and push races at Meta scale.
- **Structural Weaknesses:**
  1. **GPL-2.0 Copyleft Wall:** Blocks permissive commercial/library reuse and ecosystem embedding.
  2. **The "Half-Open-Sourced" Gap:** EdenFS and Mononoke are officially unsupported for external production use; OSS adopters do NOT actually get Commit Cloud, lazy segmented changelog, or server-side push-rebase!
  3. **Split-Brain `.git` vs `.sl` Interop:** Choosing `.git` sacrifices scalability and breaks LFS/attributes/tags; choosing `.sl` breaks standard `git` tooling completely.
  4. **Modal Blocking Conflicts & Heavy Polyglot Footprint:** Still halts on merge conflicts, lacks working-copy-as-commit undo, depends on Python+C+++Rust+Node, and locks stacked PRs to GitHub only.
- **Current Target Consumers:** Meta engineers, very large monorepo engineering organizations (hundreds to thousands of developers), and GitHub stacked-PR teams who want ISL visual graph UX.

---

## 4. Late-2026 landscape & the unoccupied strategic sweet spot

By late 2026, version control is undergoing a structural inflection point:
- **Upstream Git (`2.52–2.56` → `3.0`)** is incrementally introducing Rust internally, yet remains permanently constrained by its 2005 CLI/index/blocking-conflict legacy.
- **New AI-era server-first experiments** (e.g., Anthropic's internal Scion, Oak, Tessra, Freestyle Git, Epic's Lore) demonstrate surging demand for **virtual/headless agent workspaces, server-side commits/merges, semantic provenance, and `O(working set)` scaling** — yet each sacrifices standard `.git` drop-in interoperability, open-source self-hostability, or production maturity.

### The unoccupied strategic gap ONLY `arks v2.0` can capture

No existing open-source VCS simultaneously delivers ALL FIVE properties:
1. **100% Drop-In Git/Forge Compatibility** (`alias git=arks`, pure `.git`, submodules, LFS, hooks, signing — **already Verified in `arks v1`**).
2. **Non-Modal Algebraic VCS Semantics** (first-class algebraic conflicts, stable Change IDs, lock-free MVCC Operation Journal, guarded auto-snapshots, Revsets — **absorbing & transcending `jj`**).
3. **`O(working set)` Scale + Stacked-Diff & Visual Graph Excellence** (zero-copy/headless workspaces, clean-room OS-API VFS, segmented DAG index, Smartlog, embedded Zero-Node Interactive Graph UI, `absorb`, Commit Fabric, server-side `push --onto` — **absorbing & transcending `sapling` WITH a real open-source server!**).
4. **Agent-Native Swarm Revision Substrate** (hybrid Leases + Lock-Free CRDT Journal, 1,000-way in-memory speculative sandboxes, cryptographic verification attestations, headless server Commit API — **beyond both `jj` and `sapling`**).
5. **Clean-Room `Apache-2.0 OR MIT` Single Static Rust Binary** (zero GPL-2.0, zero `gix`, zero `git`/`gh` subprocesses, zero Python/Node runtime).

---

## 5. Architectural recommendation

Promote this research into a clean-room `v2.0` design canon (`design / not yet Claimed`) consisting of:
- [[adr:root/20261129153000]] — Clean-Room Dual-License & 7-Pillar Kinetic Architecture Decision.
- [[sot:root/arks-v2-nextgen-kinetic-architecture]] — Normative `v2.0` Kinetic Architecture Specification (Version `0.1.0`, design intent).
- [[plan:root/20261129153000]] — Bottom-Up Phased Roadmap (`V2-P0`–`V2-P6`) & Clean-Room Verification Gates (`G40–G49`).

Existing `v1.x` active SoTs MUST remain untouched and strictly non-regressing until each `v2.0` phase passes its clean-room Docker gate.

---

## 6. Primary conceptual references (public documentation only; zero source code)

1. Jujutsu Official Documentation — First-Class Conflicts: `https://docs.jj-vcs.dev/latest/technical/conflicts/` (conceptual odd-length tree expression model & simplification).
2. Jujutsu Official Documentation — Operation Log: `https://docs.jj-vcs.dev/latest/operation-log/` (conceptual view snapshots & lock-free concurrent operations).
3. Jujutsu Official Documentation — Architecture & Git Compatibility: `https://docs.jj-vcs.dev/latest/technical/architecture/` · `https://docs.jj-vcs.dev/latest/git-compatibility/` (backend separation, colocation tradeoffs, missing Git features).
4. Jujutsu Official Documentation — Sapling Comparison & Changelog (`v0.47.1`): `https://docs.jj-vcs.dev/latest/sapling-comparison/` · `https://docs.jj-vcs.dev/latest/changelog/` (Apache-2.0 license, feature parity status as of Nov 2026).
5. Meta Sapling SCM Official Documentation — Differences from Git, Smartlog, Undo, Git Support Modes, Scale Overview, ISL: `https://sapling-scm.com/docs/introduction/differences-git/` · `https://sapling-scm.com/docs/overview/smartlog/` · `https://sapling-scm.com/docs/overview/undo/` · `https://sapling-scm.com/docs/git/git_support_modes/` · `https://sapling-scm.com/docs/scale/overview/` · `https://sapling-scm.com/docs/addons/isl/`.
6. Meta Engineering Blog — *Sapling: Source control that's user-friendly and scalable* (2022-11-15): `https://engineering.fb.com/2022/11/15/open-source/sapling-source-control-scalable/` (Mononoke/EdenFS/Commit Cloud/ReviewStack overview; GPL-2.0 core / MIT ISL licensing).
7. `arks` Internal Canon — [[sot:root/product-intent]], [[sot:root/crate-architecture]], [[sot:root/lease-concurrency-intent]], [[sot:root/arks-self-host-server]], [[sot:root/arks-cli-personality-factory]], `docs/completion.md`, `docs/limits.md`.
