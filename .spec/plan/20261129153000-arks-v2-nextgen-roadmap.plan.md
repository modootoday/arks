---
id: plan:root/20261129153000
title: arks v2.0 Next-Generation Kinetic Architecture — phased bottom-up roadmap, consumer adoption plan, and clean-room gates (V2-P0..V2-P6)
status: active
created: 2026-11-29T15:30:00Z
updated: 2026-11-29T15:30:00Z
tags: [plan, v2, roadmap, kinetic, bottom-up, clean-room, gates, adoption, multi-agent, design]
verify: manual
rel:
  depends_on:
    - research:root/20261129153000
    - adr:root/20261129153000
    - sot:root/arks-v2-nextgen-kinetic-architecture
    - sot:root/product-intent
    - sot:root/crate-architecture
    - sot:root/product-verification-clean-room
    - sot:root/program-roadmap
---

# `arks v2.0` Next-Generation Kinetic Architecture — Phased Delivery & Adoption Plan

**Planning posture:** Design-phase execution roadmap (`not yet started`; zero `v2.0` gates Claimed). Strictly obeys bottom-up inner→outer crate delivery ([[sot:root/product-intent]], [[sot:root/crate-architecture]]), Room-B clean-room IP isolation ([[adr:root/20261129153000]] D1), and 100% `v1.x` non-regression.

---

## 1. Target consumer positioning & zero-friction adoption journeys

| Consumer Segment | Primary Pain Today | `arks v2.0` Value Proposition | Zero-Friction Entry Path |
|------------------|--------------------|-------------------------------|--------------------------|
| **1. Everyday Git Developers** | Git UX traps (index/stash/conflict paralysis, scary rebases) vs high switching cost of `jj`/`sl` | Keep `alias git=arks` everywhere; opt into `arks sl`, `arks undo`, `arks absorb`, and non-blocking conflicts repo-by-repo with 100% `.git` safety | `arks shim install` → `arks kinetic enable` |
| **2. Stacked-PR Product Teams (GitHub / GitLab / Self-Host)** | Painful `rebase -i`, broken stacked PRs, GitHub-only tooling lock-in | First-class `ChangeUid`, auto-restack, `arks stack submit\|sync` across `arks serve`, GitHub & GitLab, plus embedded `arks ui` drag-and-drop graph | `arks sl --live` + `arks stack submit` + `arks ui` |
| **3. Large Monorepo Organizations** | `O(repo)` checkout/status latency; Meta's Mononoke/EdenFS unusable in OSS & GPL-2.0 | `Apache-2.0 OR MIT` single Rust binary with `K-DAG` segmented index, `.arks/profiles`, CoW/OS-API VFS, and Commit Fabric | `arks clone --profile=<team>` + `arks serve` |
| **4. AI Coding Agent Platforms & Swarms (10–1,000+ Agents)** | Worktree disk explosion, lock/push storms, unrecoverable agent mistakes, lack of verification proofs | 5ms headless in-memory sandboxes, hybrid `arks-lease v2` + lock-free MVCC `K-Journal`, non-blocking `K-Merge` fan-in, cryptographic attestations, server `push --onto` | `arks sandbox fork --in-memory` + `arks swarm integrate` + Headless Commit API |
| **5. Security-First / Air-Gapped Enterprises** | Fragmented Git+Forge+CI stack, CVE exposure, copyleft GPL legal hurdles | Single static CVE-zero Rust binary (`Apache-2.0 OR MIT`) unifying Git client, stacked forge, SSH/TLS, LFS, RBAC/2FA, and tamper-evident audit logs | `arks serve --root /srv/repos` |

---

## 2. Bottom-up phased delivery roadmap (`V2-P0` through `V2-P6`)

Each phase MUST complete its Room-B Clean-Room IP Gate and Docker Clean-Room Verification Gate before the next outer phase claims readiness.

### Phase `V2-P0` — Spec Canonization, License Guardrails & Clean-Room Room-B Charter
- **Scope:**
  - Owner sign-off on Open Decisions `OD-1` through `OD-5` in [[sot:root/arks-v2-nextgen-kinetic-architecture]].
  - Add automated CI license & provenance policy gate (`Apache-2.0 OR MIT` allowlist, hard-fail on any GPL/LGPL/AGPL, `gix`, or CELIR crate in `Cargo.lock`).
  - Establish `v2.0` Docker clean-room fixture harness skeleton under `verify/` (non-regressing all `v1.x` gates).
- **Acceptance Gate:** `G40` (Clean-Room IP & License Policy Gate + `v1.x` full green baseline).

### Phase `V2-P1` — Inner Engine Foundation: `K-Store` + `K-Merge` + `K-Journal` (`crates/arks-kinetic`)
- **Ring:** 4–5 (strictly inward deps on Rings 0–4 only).
- **Scope:**
  - Implement Dual-Plane storage under `.git/arks/v2/` (`KineticEnvelope`, `ChangeUid`, lineage graph, GC keep-refs, external-`git` import reconciliation).
  - Implement `K-Merge` algebraic signed-multiset conflict lattice, canonical cancellation/simplification, lazy subtree traversal, same-change policy, and Clean Git Materialization Projection (zero `.jjconflict-*` dirs; `git fsck --full --strict` clean on conflicted revisions!).
  - Implement `K-Journal` lock-free MVCC Operation DAG, atomic view commits, CRDT 3-way view merge, `op log`, `undo`/`redo`/`--at-op`, and bounded `gc-journal` compaction.
- **Acceptance Gates:**
  - `G41` (**Dual-Plane & `git fsck` Purity Gate**): 1,000 randomized interleaved `arks` Kinetic + stock `git 2.39.5` mutations including conflicted revisions pass `git fsck --full --strict` with zero corruption and zero `.jjconflict-*` tree leaks.
  - `G42` (**Algebraic Conflict & Lock-Free MVCC Stress Gate**): Property-based algebraic invariants (`rebase` + `rebase-back` cancellation, revert cancellation, descendant resolution propagation) + 64-process concurrent lock-free op-log storm with 0 lost operations and deterministic CRDT convergence.

### Phase `V2-P2` — Query Engine & Kinetic CLI Workflows (`crates/arks-revset` + Ring 7 `arks`)
- **Ring:** 5 (`arks-revset`) + 7 (`arks` native personality only).
- **Scope:**
  - Implement `K-DAG` segmented interval commit-graph index + changed-path Bloom filters.
  - Implement `arks-revset` parser, optimizer, and evaluator (`Revset` + `Fileset`).
  - Implement `K-Flow` Guarded Auto-Snapshotting (size fence, secret quarantine, `.git/HEAD` build-system stabilization) and native Kinetic commands: `arks sl`, `draft`, `next`, `prev`, `amend --to`, `absorb`, `split`, `fold`, `compose`, `converge`, `undo --preview/-i`, `op`, `conflict --json`.
  - Integrate `arks-lease v2` scoped path/change-ID intent leases with `K-Journal`.
- **Acceptance Gates:**
  - `G43` (**Kinetic UX & Personality Isolation Gate**): End-to-end clean-room journeys for `sl`, `absorb`, `split`, `fold`, `compose`, `undo`, `revset`, secret quarantine, and build-system HEAD stability — while proving 100% byte-identical `v1.x` oracle parity under `ARKS_PERSONALITY=git` and `=gh`.

### Phase `V2-P3` — `O(working-set)` Virtualization & In-Memory Agent Workspaces (`K-Scale`)
- **Ring:** 5–6 (`arks-kinetic` + optional `crates/arks-vfs`).
- **Scope:**
  - Implement Tier 1A **Headless In-Memory Agent Workspaces** (`arks ws exec --in-memory`) operating directly over `arks-store` with zero disk checkout.
  - Implement Tier 1B **OS-Native CoW / Reflink Workspaces** (`FICLONE`, `clonefile`, ReFS) + `.arks/profiles/*.toml` versioned sparse profiles.
  - Implement Tier 3 embedded cross-platform FS-watcher + hierarchical Merkle `dirstate-v2` (`O(changed files)` snapshots).
  - Implement optional Tier 2 clean-room pure-Rust `arks-vfs` (Linux FUSE3 first, then macOS FileProvider/FUSE-T and Windows ProjFS).
- **Acceptance Gates:**
  - `G44` (**100-Agent Workspace Scale Gate**): Spawn 100 concurrent isolated agent workspaces (in-memory & CoW) against a 50,000-file fixture repo, measuring spawn latency, RSS, disk delta, and zero cross-workspace contamination.
  - `G45` (**Monorepo `K-DAG` & Lazy Scale Gate**): Measure `O(changed files)` status/snapshot and `O(1)` ancestry queries across a 100k-commit synthetic graph + optional FUSE3 clean-room mount test on Linux.

### Phase `V2-P4` — Unified Forge Evolution: Embedded `arks ui`, Stacked PRs & Commit Fabric (`K-Forge`)
- **Ring:** 6–7 (`arks-protocol`, `arks-remote`, `arks-server`, `arks-hub`, `arks`).
- **Scope:**
  - Implement negotiated Protocol v2 `arks-kinetic-v1` capability (envelope sync, lazy `K-DAG` segment fetch, Commit Fabric background mirroring).
  - Implement Server-Side Atomic Push-Rebase (`arks push --onto <branch>`) inside `arks serve`.
  - Implement native Stacked PRs in `arks serve` + forge-agnostic `arks stack submit|sync` for GitHub & GitLab via `arks-hub` + `arks sl --live`.
  - Ship embedded Zero-Node, strict-CSP **Interactive Kinetic Graph UI** (`arks ui` local + `arks serve` remote) with drag-and-drop non-blocking rebase, stacked-diff viewer, undo scrubber, and live agent swarm topology.
- **Acceptance Gates:**
  - `G46` (**Commit Fabric & Server Push-Rebase Contention Gate**): 32 concurrent agents pushing disjoint edits via `arks push --onto main` succeed with **0 client-side retry rejections**; simulated pod eviction recovers 100% of local work via Commit Fabric.
  - `G47` (**Stacked PR & Zero-Node UI Security/E2E Gate**): Clean-room multi-commit stack submit/amend/restack/land cycle against `arks serve` + mock GitHub/GitLab APIs + CSP/XSS/CSRF/RBAC verification of `arks ui`.

### Phase `V2-P5` — Agent-Native Revision Substrate (`K-Agent`)
- **Ring:** 6–7 (`arks-server`, `arks-lease`, `arks-agent`, `arks`).
- **Scope:**
  - Ship `arks sandbox fork|eval|promote|discard` with SHA-256-chained Verification Attestations bound to `ChangeUid`.
  - Ship Structured Intent & Provenance envelopes queryable by Revsets (`verified()`, `agent()`, `task()`).
  - Ship **Headless Server Commit API** (`/api/v1/repos/{owner}/{repo}/kinetic/*`) with RBAC-scoped agent tokens.
  - Ship `arks swarm integrate` deterministic multi-agent fan-in pipeline with structured conflict delegation.
- **Acceptance Gates:**
  - `G48` (**Autonomous Swarm E2E Gate**): 24 concurrent autonomous agent workers execute speculative sandbox forks, attach verification attestations, perform headless API commits, and converge cleanly via `arks swarm integrate` + `arks push --onto main` with full auditability and 1-command wave rollback.

### Phase `V2-P6` — `v2.0.0` Release Readiness, Migration Guides & Public Parity Proof
- **Scope:**
  - Full cross-OS CI matrix (Linux x86_64/arm64 glibc+musl, macOS arm64/x86_64, Windows x86_64/arm64), OSV CVE-0 audit, CycloneDX SBOM, and documentation refresh (`docs/` human narrative — English-only, receipt-backed).
  - Complete migration playbooks for users coming from Git, `jj`, and `sapling`.
- **Acceptance Gate:** `G49` (**`v2.0.0` Integrated Pre-Release Gate**: all `v1.x` gates + `G40–G48` green simultaneously in Docker clean-room).

---

## 3. Target design KPIs (aspirational design targets — NOT measured claims)

| Metric | Target (to be proved in `G41–G49`) |
|--------|------------------------------------|
| `v1.x` Git / `gh` / `daemon` / `serve` regression | **0 regressions** (`185/185`, `1,852/1,852`, `171/171`, `37/37`) |
| `git fsck --full --strict` after Kinetic ops (incl. conflicts) | **100% PASS** |
| Headless in-memory agent sandbox spawn | **<5 ms**, **0 B** working-tree disk write |
| 32-agent concurrent `arks push --onto main` (disjoint files) | **100% first-attempt success** (0 push-race rejects) |
| 64-process concurrent `K-Journal` write storm | **0 lock failures**, **0 lost operations**, deterministic join |
| Third-party GPL / `gix` / CELIR dependencies | **0** |
| OSV.dev known vulnerabilities in `Cargo.lock` | **0** |

---

## 4. Risk register & mitigations

| Risk | Severity | Mitigation |
|------|----------|------------|
| Clean-room IP / license contamination (GPL-2.0 or copied code) | Critical | Two-Room separation; Room-B implementers read only `.spec/` + `arks`; CI `cargo-deny` / SPDX allowlist (`Apache-2.0 OR MIT` only) |
| Dual-Plane desync when users mix stock `git` and `arks` Kinetic | High | Automatic `ExternalGitImport` reconciliation on command entry; `git fsck` clean projection invariant (`G41`) |
| Auto-snapshot tracking build artifacts or secrets | High | Mandatory Size Fence (`10 MiB`), Secret Quarantine guard, and build-system `.git/HEAD` stabilization (`G43`) |
| Unbounded disk growth in `.git/arks/v2/journal/` | Medium | Bounded retention checkpointing + `arks maintenance gc-journal` integrated into `arks maintenance` |
| Cross-OS VFS fragility (macOS/Windows kernel changes) | Medium | Tier 1A (In-Memory) + Tier 1B (OS CoW) + Tier 3 (FS-Watcher) deliver 90%+ of scale benefit with zero kernel/driver friction; Tier 2 VFS stays cleanly optional (`arks-vfs`) |
| Scope creep destabilizing `v1.x` GA users | High | Strict ring isolation (`arks-kinetic` additive), opt-in Kinetic mode initially (`OD-1`), mandatory `v1.x` clean-room CI on every PR |
