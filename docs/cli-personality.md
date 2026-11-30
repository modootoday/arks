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

- **git** — no forge unified sections and no Kinetic Mode verbs; everyday status/config/porcelain and classic `lease` stay strictly Git-compatible.
- **gh** — surveyed `gh` leaf grammar only; no Git porcelain or Kinetic Mode verbs unless that `gh` leaf already owns the noun.
- **arks** — **Two-Tier Hybrid CLI** built on an adaptive `CommandLayer` + `CommandFactory` registry:
  - **Classic Git** + **flat forge leaves** (`pr`, `issue`, `auth`, `release`, …); nested `arks hub …` is transitional only.
  - **Universal Kinetic umbrella (`arks kinetic <subcmd>`):** owns lifecycle (`enable`, `status`, `gc-journal`), advanced/cloud (`compose`, `converge`, `fabric`), AND transparently forwards every Kinetic v2.0 verb (`sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `undo`, `redo`, `op`, `conflict`, `revset`, `stack`, `ui`, `workspace`/`ws`, `sandbox`, `swarm`, `lease`). Run `arks kinetic --help` to see the complete v2.0 map in one screen.
  - **First-class flat shortcuts:** high-frequency daily flow (`sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `undo`, `redo`, `op`, `conflict`, `revset`, `stack`, `ui`) and multi-agent verbs (`workspace` / alias `ws`, `sandbox`, `swarm`, unified `lease`) sit flat beside Git (`arks`-only extensions: `init --kinetic`, `push --onto`, `clone --profile`, `log --smart`, `log -r`).
  - **Machine introspection for AI agents & tooling:** `arks help --json` emits a structured personality-filtered command, alias, subcommand, and flag-extension catalog directly from the live command registry.
  - **Distinct hosting, daemon, and LLM bot roles:** **`arks serve`** (self-hosted HTTP/SSH/LFS/forge server), **`arks daemon`** (`git://` daemon), **`arks ui`** (embedded Zero-Node Kinetic Graph browser UI vs terminal **`arks gui`**), and **`arks agent`** (optional OpenAI-compatible/Ollama LLM review bot, distinct from `sandbox`/`swarm`).

CI and scripts that today call `git` / `gh` should use the **peer** personalities so they receive peer-native stdout and exit codes with zero Kinetic verb leakage. Unified `arks` is for humans and arks-native automation that **opts into** merged semantics or Kinetic Mode ([Kinetic Mode](../kinetic/)).

## Overlap leaves (`status`, `config`, `repo`, …)

Under personality **arks**:

1. **Parse** Git grammar first; fall through to forge grammar if not a valid/applicable Git form.
2. **Output** a unified Git + Forge view by default (not “pick one peer only”).
3. **Exit** fail-closed: non-zero if either enabled layer fails (unless single-peer flags isolate one peer).

Hard-renames such as `inbox` / `forge-config` are **demoted optional aliases** only — not the taught primary nouns.

## Honesty

Personality dispatch, the adaptive `CommandFactory` / `CommandRegistry` / `OverlapFacade`, named exit tables, Option C Two-Tier Hybrid CLI (`65/65` help cases, `arks help --json`, unified `lease`, read-only opt-in safety, `0` leaked internal tokens), and strict `git`/`gh` Kinetic personality isolation (`0` regressions on the 1:1 stock-Git exhaustive oracle) are clean-room verified in Docker ([zero-partial receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129010000-v1-0-0-zero-partial-verified/receipt.json) · [Kinetic personality isolation receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164000-v200-g43-kinetic-ux-and-personality/receipt.json) · [CLI UX & adaptive factory receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130034205-v200-cli-ux-governance/receipt.json)). Product paths never spawn `git` or `gh`.

Owning specs: [personality factory](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-cli-personality-factory.sot.md), [output/exit contract](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-cli-output-exit-contract.sot.md), [Kinetic architecture](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md).

## Next

[Kinetic Mode](../kinetic/) [Alias git → arks](../alias-git-arks/) [Completeness](../completion/) [Forge client](../arks-hub/) [Getting started](../getting-started/)
