---
title: CLI personality
description: Single binary arks — git, gh, and arks personalities
nav_order: 35
interactive_widget: cli-explorer
sections:
  - what
  - resolve
  - overlap
  - honesty
  - {c: cta, name: next}
---

# CLI personality

The published binary is **`arks` only**. Drop-in for stock tools is **personality dispatch** — not a second crates.io binary named `git` or `gh`.

## Personalities

| Personality | When | Behavior |
|-------------|------|----------|
| **git** | `alias git=arks`, basename `git`, or `ARKS_PERSONALITY=git` | Peer-pure Git argv, stdout shape, and exit-code semantics |
| **gh** | `alias gh=arks`, basename `gh`, or `ARKS_PERSONALITY=gh` | Peer-pure forge-client argv, stdout, and exit codes |
| **arks** (default) | Bare `arks` | **Git-first** merged surface: porcelain + flat forge leaves; unified overlap output/exit where designed |

Resolution order (first wins): explicit `ARKS_PERSONALITY` → argv0 / shim basename → default `arks`.

<div id="arks-cli-explorer" class="arks-widget" data-router-url="../assets/data/cli-router.json"></div>

## What each personality owns

- **git** — no forge unified sections and no Kinetic Mode verbs; everyday status/config/porcelain stay strictly Git-compatible.
- **gh** — surveyed `gh` leaf grammar only; no Git porcelain or Kinetic Mode verbs unless that `gh` leaf already owns the noun.
- **arks** — flat forge leaves (`pr`, `issue`, `auth`, `release`, …) and all **22 Kinetic Mode verbs** (`kinetic`, `sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `compose`, `converge`, `undo`, `redo`, `op`, `conflict`, `revset`, `ws`, `fabric`, `stack`, `ui`, `sandbox`, `swarm`) sit beside Git; nested `arks hub …` is **transitional** only. Hosting is **`arks serve`** (not hub). Daemon is **`arks daemon`**. Optional **`arks agent …`**.

CI and scripts that today call `git` / `gh` should use the **peer** personalities so they receive peer-native stdout and exit codes with zero Kinetic verb leakage. Unified `arks` is for humans and arks-native automation that **opts into** merged semantics or Kinetic Mode ([Kinetic Mode](../kinetic/)).

## Overlap leaves (`status`, `config`, `repo`, …)

Under personality **arks**:

1. **Parse** Git grammar first; fall through to forge grammar if not a valid/applicable Git form.
2. **Output** a unified Git + Forge view by default (not “pick one peer only”).
3. **Exit** fail-closed: non-zero if either enabled layer fails (unless single-peer flags isolate one peer).

Hard-renames such as `inbox` / `forge-config` are **demoted optional aliases** only — not the taught primary nouns.

## Honesty

Personality dispatch, Registry / OverlapFacade, named exit tables, and strict `git`/`gh` Kinetic personality isolation (`0` regressions on the 1:1 stock-Git exhaustive oracle) are clean-room verified in Docker ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json) · [Kinetic personality isolation receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164000-v200-g43-kinetic-ux-and-personality/receipt.json)). Product paths never spawn `git` or `gh`.

Owning SoTs: [personality factory](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-cli-personality-factory.sot.md), [output/exit contract](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-cli-output-exit-contract.sot.md), [Kinetic architecture](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md).

## Next

[Kinetic Mode](../kinetic/) [Alias git → arks](../alias-git-arks/) [Completeness](../completion/) [Forge client](../arks-hub/) [Getting started](../getting-started/)
