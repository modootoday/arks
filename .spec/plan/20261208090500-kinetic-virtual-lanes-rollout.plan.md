---
id: plan:root/20261208090500
title: Kinetic Virtual Lanes, Bookmark Unification, and Plugin 2.2.0 Rollout Plan
status: active
created: 2026-12-08T09:05:00Z
updated: 2026-12-08T09:05:00Z
tags: [plan, v2, kinetic, virtual-lanes, bookmark, worktree, workspace, share-cache, plugin-2-2-0]
rel:
  depends_on:
    - research:root/20261208081500
    - adr:root/20261208090000
    - sot:root/arks-kinetic-virtual-lanes
    - sot:root/arks-built-in-agentic-skills
---

# Kinetic Virtual Lanes, Bookmark Unification, and Plugin 2.2.0 Rollout Plan

Executable bottom-up delivery plan implementing [[sot:root/arks-kinetic-virtual-lanes]] and the `2.2.0` Agent Skills extension in [[sot:root/arks-built-in-agentic-skills]] on `v2.0` (`Cargo.toml` version remains frozen per Level A2 release rules until owner approval).

## Phases

| Phase | Scope | Exit Criteria |
|---|---|---|
| **VL1 · Spec Canonization & Research Sync** | Sync [[research:root/20261208081500]] onto `v2.0`; author [[sot:root/arks-kinetic-virtual-lanes]], [[adr:root/20261208090000]], and this plan; update [[sot:root/arks-built-in-agentic-skills]] for `2.2.0`. | `npx -y @modootoday/specfold check --changed origin/v2.0` passes with `0` errors and `0` warnings on changed docs; `0` Hangul; Spec-first commit landed on `v2.0`. |
| **VL2 · `arks-kinetic` Lane Engine & Lease Affinity** | Implement `.git/arks/kinetic/lanes/<lane>.json` manifest storage + safe lane-name validation, Myers hunk-ownership diffing/extraction, algebraic composite working-tree projection, isolated single-lane tree reconstruction onto `base_commit_oid`/`head_commit_oid`, `K-Journal` operation logging, `ConflictManifest` overlap checks in `crates/arks-kinetic`, and `lane` affinity in `crates/arks-lease`. | `cargo test -p arks-kinetic -p arks-lease` passes; `#![forbid(unsafe_code)]` preserved; zero `gix` or `git`/`gh` subprocess spawns. |
| **VL3 · `arks lane` CLI & `ARKS_LANE` Auto-Attribution** | Wire `arks lane create\|list\|status\|apply\|unapply\|assign\|commit\|absorb\|push [--json]` (and `arks kinetic lane`) in `crates/arks` strictly under `Personality::Arks`; add `ARKS_LANE=<name>` auto-attribution, `arks lease acquire --lane <name>`, and `arks undo --preview` / `arks undo` rollback coverage. | `cargo test -p arks` lane integration suite passes (disjoint multi-lane commits preserve sibling edits, same-hunk overlap fails closed, `undo` restores exact state); `ARKS_PERSONALITY=git\|gh` regression-free. |
| **VL4 · `arks bookmark` & `worktree` / `ws` Unification + `sl`/`ui`** | Wire `arks bookmark create\|move\|rename\|delete\|track\|list [--json]` with `ChangeUid` rewrite tracking (`amend`/`absorb`/`split`/`fold`/`stack sync`), bidirectional `refs/heads/<name>` sync, and `RefState::Conflicted` recovery; unify `crates/arks/src/cmd/worktree.rs` (`add\|remove\|prune`) with `WorkspaceRecord`/`WorkspaceView` when Kinetic is enabled (strict no-op when disabled); render virtual lanes, worktrees, and CoW workspaces uniformly in `arks sl` and `arks ui`. | `cargo test -p arks -p arks-server` passes for bookmark evolution, divergence recovery, worktree/ws parity, disabled-mode no-op, and `sl`/`ui` JSON/HTML rendering. |
| **VL5 · `--share-cache` CoW Acceleration & Clean-Room Gates** | Add opt-in `--share-cache` to `arks ws spawn --cow --profile <name>` with path-traversal and canonical symlink-escape containment checks (Windows ProjFS remains explicitly deferred to a follow-up track); run Docker clean-room acceptance suite (`git fsck --full --strict`, multi-lane concurrency, bookmark conflicts, worktree/ws parity, `--share-cache` containment, and `v1.x` non-regression). | Docker clean-room receipt committed under `.spec/evidence/`; `0` `v1.x` regressions; `git fsck --full --strict` clean across all scenarios. |
| **VL6 · Mandatory Co-Evolution: Agentic Skills & 5-CLI Plugin `2.2.0` Sync** | Synchronously update: (1) `skills/parallel-lane/SKILL.md`, `skills/stacked-pr/SKILL.md`, `skills/kinetic-flow/SKILL.md`, `skills/kinetic-workspaces/SKILL.md`; (2) `rules/AGENTS.md` (Priority 0 routing for `arks lane` & `arks bookmark`) and `agents/arks-kinetic-operator.md`; (3) all 7 JSON plugin manifests (`plugin.json`, `mcp.json`, `mcp_config.json`, `hooks.json`, `gemini-extension.json`, `.claude-plugin/plugin.json`, `.claude-plugin/marketplace.json`) bumped to `version: "2.2.0"` with updated `suggestedPrompts`; (4) `crates/arks-agent/src/skills.rs` (`BUILTIN_SKILLS`, YAML 1.2 + 7-manifest tests) and user `docs/` (`docs/agent-skills.md`, `docs/kinetic-workspaces.md`, `docs/kinetic.md`). | `cargo test -p arks-agent` passes (`BUILTIN_SKILLS` byte parity + 7-manifest `2.2.0` validation); `claude plugin validate --strict .`, `agy plugin validate --strict`, and `gemini extensions validate` pass (honestly noting any absent host CLI); `spec check` clean; zero Hangul. |
