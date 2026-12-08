---
id: adr:root/20261208090000
title: Adopt Kinetic Virtual Lanes, Bookmark ChangeUid Sync, and Unified Worktree/Workspace Registration
status: active
created: 2026-12-08T09:00:00Z
updated: 2026-12-08T09:00:00Z
tags: [adr, v2, kinetic, virtual-lanes, bookmark, worktree, workspace, share-cache, agent-skills]
rel:
  depends_on:
    - research:root/20261208081500
    - sot:root/arks-lease
    - sot:root/arks-built-in-agentic-skills
    - adr:root/20261119200000
    - adr:root/20261202120500
---

<!-- Cross-references (on `v2.0` line): `sot:root/arks-v2-nextgen-kinetic-architecture`, `sot:root/arks-repository-layout-and-history-preservation`, `adr:root/20261129153000`. -->

# Adopt Kinetic Virtual Lanes, Bookmark `ChangeUid` Sync, and Unified Worktree/Workspace Registration

Date: **2026-12-08 UTC**.

## Context

On `v2.0`, `arks` provides multi-workspace primitives (`arks ws spawn --in-memory|--cow|--vfs|--physical`), `K-Merge` algebraic composition (`arks compose`), `arks absorb`, `ChangeUid` tracking, and `K-Journal` undo. However, as documented in [[research:root/20261208081500]], developers and coding agents working inside a single physical checkout still encounter four gaps:

1. One physical working tree supports only one active `@` `WorkspaceView` at a time, forcing concurrent edits into tangled diffs or separate folders.
2. Standard `arks worktree` does not register linked worktrees into `K-Journal` when Kinetic mode is active, and Kinetic lacks a dedicated `arks bookmark` command bridging `ChangeUid` rewrites with `refs/heads/*`.
3. `--in-memory` workspaces are opaque to host IDEs, LSPs, and compilers (`cargo`, `tsc`), whereas `--cow` workspaces rebuild `target/` or `node_modules/` from scratch without shared cache opt-in.
4. Built-in Agent Skills and the multi-CLI plugin surface (`2.1.0`) must evolve in lockstep so agents pick single-path lanes vs isolated workspaces appropriately.

## Decision

1. **Adopt a 3-Layer Hybrid Architecture on `v2.0` (Dual-Plane Git-Pure):**
   - **Layer 1 (P0) — Single-Path Kinetic Virtual Lanes (`arks lane`):** Persist lane state and hunk ownership manifests at `$GIT_COMMON_DIR/arks/kinetic/lanes/<lane>.json`, project applied lanes into the single physical working directory via algebraic `K-Merge` composition, support isolated single-lane commits (`arks lane commit <name>`) that preserve sibling lanes' uncommitted edits, auto-attribute edits via `ARKS_LANE` and `arks lease acquire --lane <name>`, fail closed on same-hunk overlaps (or materialize structured `ConflictManifest` records), and record every mutation in `K-Journal` for `arks undo --preview` reversibility.
   - **Layer 2 (P1) — First-Class `arks bookmark` & Unified `worktree` / `ws`:** Introduce `arks bookmark create|move|rename|delete|track|list` tracking `ChangeUid` rewrites bidirectionally against `refs/heads/<name>` with `RefState::Conflicted` divergence handling; unify `arks worktree add|remove|prune` with `WorkspaceRecord`/`WorkspaceView` registration when Kinetic mode is enabled (remaining a pure Git-compat no-op when Kinetic mode is disabled); and display virtual lanes, physical worktrees, and CoW workspaces uniformly in `arks sl` and `arks ui`.
   - **Layer 3 (P2) — Opt-In `--share-cache` CoW Acceleration; Defer Windows ProjFS:** Add opt-in `--share-cache` to `arks ws spawn --cow --profile <name>` with strict path-traversal and canonical symlink-escape containment checks. Explicitly **defer** a Windows Projected File System (`ProjFS`) backend in `crates/arks-vfs` to a separate follow-up R&D track.
2. **Preserve `v1.x` & `.git` Purity Invariants:** All new verbs are strictly `Personality::Arks`, keep `ARKS_PERSONALITY=git` and `ARKS_PERSONALITY=gh` untouched, maintain `git fsck --full --strict` `.git` purity, avoid `.jjconflict-*` dummy trees, avoid CELIR ([[adr:root/20261119200000]]), and avoid `gix` or stock `git`/`gh` subprocess spawns.
3. **Enforce Mandatory `2.2.0` Agentic Skills & 5-CLI Plugin Co-Evolution:** Require synchronous updates to `skills/` (`parallel-lane`, `stacked-pr`, `kinetic-flow`, `kinetic-workspaces`), `rules/AGENTS.md`, `agents/arks-kinetic-operator.md`, all 7 JSON plugin manifests (`2.2.0`), `crates/arks-agent/src/skills.rs`, and `docs/` as the mandatory final phase of the rollout plan.

## Consequences

- **Positive:** Developers and AI agents gain zero-duplication, single-directory parallel lanes that share IDE/LSP/`target/` state seamlessly, plus explicit `ChangeUid`-aware bookmarks and unified worktree visibility—while retaining `--cow --share-cache` when separate compilers are truly required.
- **Trade-off:** Single-directory lanes share one build/test tree, so mutually incompatible lockfile or compiler builds still require `arks ws spawn --cow`; hunk-level isolation enforces fail-closed coordination when two lanes edit identical lines. Deferring Windows ProjFS keeps scope focused and avoids Windows kernel-feature gating during `v2.0` lane delivery.
- **Verification:** Acceptance requires unit, integration, and Docker clean-room verification across multi-lane concurrent commits, `git fsck --full --strict`, `ARKS_LANE` + `arks lease` attribution, `RefState::Conflicted` bookmark recovery, `worktree`/`ws` parity, `--share-cache` containment, and `2.2.0` 5-CLI plugin validation.
